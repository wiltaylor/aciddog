//! Inbound webhook receiver: `POST /api/webhook/{workspace}/{hook}`.
//!
//! Hooks are declared as `webhook "<name>" { … }` blocks in the workspace's
//! `workspace.wcl` ([`crate::workspace_store::WebhookDef`]). A delivery is
//! authenticated by the hook's own secret — GitHub's `X-Hub-Signature-256`
//! HMAC when present, otherwise a shared token (`Authorization: Bearer` or
//! `X-Webhook-Token`) — never by a forge JWT, so the route works for external
//! senders and is enforced even in open mode. A verified delivery that passes
//! the hook's event/payload filters lands as task-daemon mail (`from:
//! "system"`) in the configured mailbox; the existing mail machinery (idle
//! injection, mail-worker spawn, mailbox scripts) drives the response.
//! Filtered-out deliveries still return 2xx so GitHub doesn't mark them
//! failed and retry.

use std::path::{Path, PathBuf};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::HeaderMap;
use axum::Json;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::ApiError;
use crate::routes::AppState;
use crate::taskman;
use crate::workspace_store::WebhookDef;

/// GitHub caps payloads at 25 MB but real event bodies are tiny; 1 MB is
/// generous for any sender we mail into an agent prompt.
pub const WEBHOOK_BODY_LIMIT: usize = 1024 * 1024;

/// Mail bodies feed agent prompts; cap the embedded payload dump.
const PAYLOAD_SNIPPET_LIMIT: usize = 2048;

pub async fn deliver_handler(
    State(state): State<AppState>,
    UrlPath((workspace, hook)): UrlPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let def = lookup_hook(&state, &workspace, &hook)?;
    let secret = load_secret(&state.cfg.home, &def.secret_file)?;
    authorize(&headers, &secret, &body)?;
    let payload: Value = serde_json::from_slice(&body).map_err(|_| {
        ApiError::bad_request("webhook body must be JSON (GitHub: content type application/json)")
    })?;
    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let event = event.as_deref();
    // GitHub's hook-creation handshake: verified, but never produces mail.
    if event == Some("ping") {
        return Ok(Json(json!({"ok": true, "pong": true})));
    }
    if !event_matches(def.event.as_deref(), event) || !filters_match(&def.filters, &payload) {
        return Ok(Json(json!({"ok": true, "delivered": false})));
    }
    let mail_body = format_mail_body(&hook, event, &payload);
    let message = send_system_mail(&state.cfg.taskd_sock, &workspace, &def.to, &mail_body).await?;
    Ok(Json(
        json!({"ok": true, "delivered": true, "message": message}),
    ))
}

fn lookup_hook(state: &AppState, workspace: &str, hook: &str) -> Result<WebhookDef, ApiError> {
    let not_found = || ApiError::not_found(format!("webhook {workspace}/{hook}"));
    let root = state
        .sessions
        .workspace_root(workspace)
        .ok_or_else(not_found)?;
    if !root.join("workspace.wcl").is_file() {
        return Err(not_found());
    }
    crate::workspace_store::read(&root)
        .map_err(|e| ApiError::internal(format!("read workspace.wcl: {e:#}")))?
        .webhooks
        .into_iter()
        .find(|w| w.name == hook && w.enabled)
        .ok_or_else(not_found)
}

fn load_secret(home: &Path, secret_file: &str) -> Result<String, ApiError> {
    let path = expand_home(home, secret_file);
    let secret = std::fs::read_to_string(&path).map_err(|e| {
        tracing::warn!(path = %path.display(), "webhook secret file unreadable: {e}");
        ApiError::internal("webhook secret file unreadable")
    })?;
    let secret = secret.trim().to_string();
    if secret.is_empty() {
        return Err(ApiError::internal("webhook secret file is empty"));
    }
    Ok(secret)
}

fn expand_home(home: &Path, path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(path),
    }
}

/// A GitHub HMAC signature outranks the token headers when present: a sender
/// that signs must sign correctly (no fallthrough to a weaker check).
fn authorize(headers: &HeaderMap, secret: &str, body: &[u8]) -> Result<(), ApiError> {
    if let Some(sig) = headers.get("x-hub-signature-256") {
        let ok = sig
            .to_str()
            .is_ok_and(|sig| verify_github_signature(secret, body, sig));
        return ok.then_some(()).ok_or_else(ApiError::unauthorized);
    }
    let token = headers
        .get("x-webhook-token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
        });
    match token {
        Some(token) if token_matches(secret, token) => Ok(()),
        _ => Err(ApiError::unauthorized()),
    }
}

/// Verify GitHub's `X-Hub-Signature-256: sha256=<hex>` HMAC over the raw
/// request body. `verify_slice` compares in constant time.
fn verify_github_signature(secret: &str, body: &[u8], header: &str) -> bool {
    let Some(hex_sig) = header.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(sig) = hex::decode(hex_sig) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

/// Constant-time shared-token comparison. Comparing digests instead of the
/// raw strings sidesteps `ct_eq`'s equal-length requirement (and the length
/// leak that a plain early-exit comparison would have).
fn token_matches(secret: &str, token: &str) -> bool {
    let a = Sha256::digest(secret.as_bytes());
    let b = Sha256::digest(token.as_bytes());
    bool::from(a.as_slice().ct_eq(b.as_slice()))
}

/// With no `event` configured every delivery matches; with one configured the
/// `X-GitHub-Event` header must equal it (non-GitHub senders don't send the
/// header — they should leave `event` unset).
fn event_matches(want: Option<&str>, got: Option<&str>) -> bool {
    want.is_none_or(|want| got == Some(want))
}

/// Every `dotted.path=value` filter must match a payload field (string
/// as-is; numbers/booleans by their JSON rendering).
fn filters_match(filters: &[String], payload: &Value) -> bool {
    filters.iter().all(|filter| {
        filter.split_once('=').is_some_and(|(path, want)| {
            json_path(payload, path).is_some_and(|v| value_matches(v, want))
        })
    })
}

fn json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |acc, key| acc.get(key))
}

fn value_matches(value: &Value, want: &str) -> bool {
    match value {
        Value::String(s) => s == want,
        Value::Bool(b) => want == if *b { "true" } else { "false" },
        Value::Number(n) => n.to_string() == want,
        _ => false,
    }
}

/// A readable summary first (the mail is an agent's prompt), the raw payload
/// (truncated) after for anything the summary misses.
fn format_mail_body(hook: &str, event: Option<&str>, payload: &Value) -> String {
    let mut lines = vec![match event {
        Some(event) => format!("Webhook '{hook}' received a '{event}' event."),
        None => format!("Webhook '{hook}' received a delivery."),
    }];
    for (label, path) in [
        ("action", "action"),
        ("repository", "repository.full_name"),
        ("sender", "sender.login"),
        ("workflow", "workflow_run.name"),
        ("conclusion", "workflow_run.conclusion"),
        ("url", "workflow_run.html_url"),
    ] {
        let Some(value) = json_path(payload, path) else {
            continue;
        };
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Bool(_) | Value::Number(_) => value.to_string(),
            _ => continue,
        };
        if !text.is_empty() {
            lines.push(format!("{label}: {text}"));
        }
    }
    let mut pretty = serde_json::to_string_pretty(payload).unwrap_or_default();
    if pretty.len() > PAYLOAD_SNIPPET_LIMIT {
        let mut cut = PAYLOAD_SNIPPET_LIMIT;
        while !pretty.is_char_boundary(cut) {
            cut -= 1;
        }
        pretty.truncate(cut);
        pretty.push_str("\n… [truncated]");
    }
    lines.push(format!("\nPayload (JSON):\n{pretty}"));
    lines.join("\n")
}

/// Resolve the target mailbox and send `from: "system"` mail. `to` is `user`
/// or a workspace definition name; the latter is resolved to the agent id
/// here (the daemon's own name resolution is global and rejects a name shared
/// by two workspaces) and must have an active mailbox — the error message
/// lands in the sender's delivery log, the only debugging surface a webhook
/// has. Shared with the cron scheduler's mail action.
pub(crate) async fn send_system_mail(
    sock: &Path,
    workspace: &str,
    to: &str,
    body: &str,
) -> Result<Value, ApiError> {
    let mailbox = if to == "user" {
        "user".to_string()
    } else {
        let result = taskman::call(sock, "agent.list", json!({"workspace": workspace})).await?;
        result
            .get("agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|a| {
                a.get("name").and_then(Value::as_str) == Some(to)
                    && a.get("mailbox_status").and_then(Value::as_str) == Some("active")
            })
            .and_then(|a| a.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .ok_or_else(|| {
                ApiError::internal(format!(
                    "no active mailbox '{to}' in workspace '{workspace}' — the agent/script \
                     definition must exist with `mailbox = true` (the default)"
                ))
            })?
    };
    let sent = taskman::call(
        sock,
        "mail.send",
        json!({"to": mailbox, "from": "system", "body": body}),
    )
    .await?;
    Ok(sent
        .get("message")
        .and_then(|m| m.get("id"))
        .cloned()
        .unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    // GitHub's published signature-validation test vector.
    const GH_SECRET: &str = "It's a Secret to Everybody";
    const GH_BODY: &[u8] = b"Hello, World!";
    const GH_SIG: &str = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn github_signature_verification() {
        assert!(verify_github_signature(GH_SECRET, GH_BODY, GH_SIG));
        assert!(!verify_github_signature("wrong secret", GH_BODY, GH_SIG));
        assert!(!verify_github_signature(GH_SECRET, b"tampered", GH_SIG));
        // Malformed header: missing prefix, bad hex.
        assert!(!verify_github_signature(
            GH_SECRET,
            GH_BODY,
            GH_SIG.trim_start_matches("sha256=")
        ));
        assert!(!verify_github_signature(
            GH_SECRET,
            GH_BODY,
            "sha256=nothex"
        ));
    }

    #[test]
    fn token_comparison() {
        assert!(token_matches("s3cret", "s3cret"));
        assert!(!token_matches("s3cret", "S3cret"));
        assert!(!token_matches("s3cret", "s3cret-but-longer"));
        assert!(!token_matches("s3cret", ""));
    }

    #[test]
    fn authorize_prefers_signature_and_rejects_missing_auth() {
        let secret = "s3cret";
        let mut headers = HeaderMap::new();
        assert!(authorize(&headers, secret, b"{}").is_err());
        headers.insert("x-webhook-token", "s3cret".parse().unwrap());
        assert!(authorize(&headers, secret, b"{}").is_ok());
        // A present-but-wrong signature must not fall through to the token.
        headers.insert("x-hub-signature-256", "sha256=00".parse().unwrap());
        assert!(authorize(&headers, secret, b"{}").is_err());
        // Bearer variant.
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer s3cret".parse().unwrap());
        assert!(authorize(&headers, secret, b"{}").is_ok());
        headers.insert("authorization", "Bearer nope".parse().unwrap());
        assert!(authorize(&headers, secret, b"{}").is_err());
    }

    #[test]
    fn filter_matching() {
        let payload = json!({
            "action": "completed",
            "number": 42,
            "ok": true,
            "workflow_run": {"conclusion": "failure"}
        });
        assert!(filters_match(&[], &payload));
        assert!(filters_match(&["action=completed".into()], &payload));
        assert!(filters_match(
            &[
                "action=completed".into(),
                "workflow_run.conclusion=failure".into()
            ],
            &payload
        ));
        assert!(filters_match(
            &["number=42".into(), "ok=true".into()],
            &payload
        ));
        assert!(!filters_match(&["action=opened".into()], &payload));
        assert!(!filters_match(&["missing.path=x".into()], &payload));
        // Objects/arrays/null never match; a filter without '=' never matches.
        assert!(!filters_match(&["workflow_run=failure".into()], &payload));
        assert!(!filters_match(&["no-equals".into()], &payload));
    }

    #[test]
    fn event_matching() {
        assert!(event_matches(None, None));
        assert!(event_matches(None, Some("push")));
        assert!(event_matches(Some("workflow_run"), Some("workflow_run")));
        assert!(!event_matches(Some("workflow_run"), Some("push")));
        assert!(!event_matches(Some("workflow_run"), None));
    }

    #[test]
    fn mail_body_summarizes_and_truncates() {
        let payload = json!({
            "action": "completed",
            "repository": {"full_name": "you/aciddog"},
            "workflow_run": {
                "name": "CI",
                "conclusion": "failure",
                "html_url": "https://github.com/you/aciddog/actions/runs/1",
                "padding": "x".repeat(4096),
            }
        });
        let body = format_mail_body("gh-actions", Some("workflow_run"), &payload);
        assert!(body.starts_with("Webhook 'gh-actions' received a 'workflow_run' event."));
        assert!(body.contains("repository: you/aciddog"));
        assert!(body.contains("conclusion: failure"));
        assert!(body.contains("url: https://github.com/you/aciddog/actions/runs/1"));
        assert!(body.contains("… [truncated]"));
        assert!(body.len() < PAYLOAD_SNIPPET_LIMIT + 512);
    }

    #[test]
    fn home_expansion() {
        let home = Path::new("/home/me");
        assert_eq!(
            expand_home(home, "~/x/s.secret"),
            PathBuf::from("/home/me/x/s.secret")
        );
        assert_eq!(
            expand_home(home, "/etc/s.secret"),
            PathBuf::from("/etc/s.secret")
        );
    }

    /// Fake-daemon round trip (the taskman `call_roundtrips_and_maps_errors`
    /// pattern): the definition name resolves to the workspace's active
    /// mailbox id and the mail is sent `from: "system"`.
    #[tokio::test]
    async fn resolves_definition_mailbox_and_sends_as_system() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("taskd.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        let resp = match req["method"].as_str() {
                            Some("agent.list") => {
                                assert_eq!(req["params"]["workspace"], "demo");
                                json!({"jsonrpc": "2.0", "id": req["id"], "result": {"agents": [
                                    {"id": "a-1", "name": "ci-fixer", "mailbox_status": "archived"},
                                    {"id": "a-2", "name": "ci-fixer", "mailbox_status": "active"},
                                    {"id": "a-3", "name": "other", "mailbox_status": "active"},
                                ]}})
                            }
                            Some("mail.send") => {
                                assert_eq!(req["params"]["to"], "a-2");
                                assert_eq!(req["params"]["from"], "system");
                                json!({"jsonrpc": "2.0", "id": req["id"],
                                       "result": {"message": {"id": "m-1"}}})
                            }
                            other => panic!("unexpected method {other:?}"),
                        };
                        let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                    }
                });
            }
        });

        let id = send_system_mail(&sock, "demo", "ci-fixer", "CI failed")
            .await
            .unwrap();
        assert_eq!(id, json!("m-1"));
        // An unknown definition is a delivery-time error, not a silent drop.
        assert!(send_system_mail(&sock, "demo", "nobody", "x")
            .await
            .is_err());
    }
}
