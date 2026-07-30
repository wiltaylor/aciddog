use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dirs::Dirs;
use crate::output::{EXIT_API, EXIT_AUTH, EXIT_CONN, coded};

/// Timeout for the slow bridge routes (pkg mutations, subman discover-models,
/// pkg draft push) — matches the bridge's own 300 s shell-out ceiling.
pub const SLOW_TIMEOUT_SECS: u64 = 300;

/// The stored login: `~/.local/state/aciddog-cli/token.json`, 0600. The token is
/// opaque (a forge JWT); expiry comes from the login response, never from
/// decoding it.
#[derive(Debug, Serialize, Deserialize)]
pub struct StoredToken {
    pub url: String,
    pub user: String,
    pub token: String,
    pub expires_at: u64,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn load_stored_token(dirs: &Dirs) -> Option<StoredToken> {
    let raw = std::fs::read_to_string(dirs.token_file()).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_stored_token(dirs: &Dirs, tok: &StoredToken) -> Result<()> {
    dirs.ensure_state()
        .with_context(|| format!("failed to create {}", dirs.state.display()))?;
    let path = dirs.token_file();
    let body = serde_json::to_string_pretty(tok)?;
    // 0600 from the first byte: create fresh rather than truncate-in-place.
    let _ = std::fs::remove_file(&path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    use std::io::Write;
    let mut f = opts
        .open(&path)
        .with_context(|| format!("failed to write {}", path.display()))?;
    f.write_all(body.as_bytes())?;
    Ok(())
}

pub fn delete_stored_token(dirs: &Dirs) {
    let _ = std::fs::remove_file(dirs.token_file());
}

/// Everything a command needs: the resolved HTTP client, the `--json` flag and
/// the directory layout (for login/logout/status).
pub struct Ctx {
    pub client: Client,
    pub json: bool,
    pub dirs: Dirs,
}

pub struct Client {
    pub base: String,
    pub token: Option<String>,
    /// Where `base` came from, in the user's terms. A connect failure names it,
    /// so "bridge not reachable at :8787" can't be read as a down bridge when
    /// it is really an ignored config file.
    url_hint: String,
    http: reqwest::Client,
    timeout: Duration,
}

impl Client {
    /// `token` precedence is resolved by the caller: --token > ACIDDOG_TOKEN >
    /// stored token.json (dropped on URL mismatch or past expiry) > none.
    /// `url_hint` likewise comes from the caller, which is the only place that
    /// knows which source won.
    pub fn new(
        base: String,
        url_hint: String,
        token: Option<String>,
        timeout_secs: u64,
    ) -> Result<Client> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Client {
            base: base.trim_end_matches('/').to_string(),
            token,
            url_hint,
            http,
            timeout: Duration::from_secs(timeout_secs),
        })
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    /// WebSocket URL for `path`, with the JWT in the query (browsers and the
    /// bridge both use `?token=` because WS clients can't set headers).
    pub fn ws_url(&self, path: &str) -> String {
        let base = if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{}", self.base)
        };
        match &self.token {
            Some(t) => {
                let sep = if path.contains('?') { '&' } else { '?' };
                format!("{base}{path}{sep}token={t}")
            }
            None => format!("{base}{path}"),
        }
    }

    /// GET with query params, unwrapping the response envelope.
    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut req = self.http.get(self.url(path)).timeout(self.timeout);
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req
            .send()
            .await
            .map_err(map_transport(&self.base, &self.url_hint))?;
        unwrap_response(resp).await
    }

    /// POST a JSON body, unwrapping the response envelope.
    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.post_with_timeout(path, body, self.timeout).await
    }

    /// POST with the long timeout for slow shell-out routes.
    pub async fn post_slow(&self, path: &str, body: Value) -> Result<Value> {
        self.post_with_timeout(path, body, Duration::from_secs(SLOW_TIMEOUT_SECS))
            .await
    }

    async fn post_with_timeout(&self, path: &str, body: Value, timeout: Duration) -> Result<Value> {
        let mut req = self.http.post(self.url(path)).timeout(timeout).json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req
            .send()
            .await
            .map_err(map_transport(&self.base, &self.url_hint))?;
        unwrap_response(resp).await
    }

    /// Raw request for the `api` escape hatch: no envelope unwrapping, the
    /// caller gets status + headers + body text verbatim.
    pub async fn raw(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, HeaderMap, String)> {
        let mut req = self
            .http
            .request(method, self.url(path))
            .timeout(Duration::from_secs(SLOW_TIMEOUT_SECS));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(map_transport(&self.base, &self.url_hint))?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, headers, text))
    }

    /// GET a streaming response (SSE) with no read timeout.
    pub async fn get_stream(&self, path: &str) -> Result<reqwest::Response> {
        let mut req = self.http.get(self.url(path));
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req
            .send()
            .await
            .map_err(map_transport(&self.base, &self.url_hint))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(status_error(status, &text));
        }
        Ok(resp)
    }
}

fn map_transport<'a>(
    base: &'a str,
    url_hint: &'a str,
) -> impl Fn(reqwest::Error) -> anyhow::Error + 'a {
    move |e: reqwest::Error| {
        if e.is_connect() || e.is_timeout() {
            coded(
                EXIT_CONN,
                format!("bridge not reachable at {base}: {e} ({url_hint})"),
            )
        } else {
            anyhow::Error::new(e)
        }
    }
}

/// Pull the human message out of an error body: the forge envelope's `error`
/// string, the bridge ApiError's `{error:{code,message}}`, or the raw text.
pub fn error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        match v.get("error") {
            Some(Value::String(s)) => return s.clone(),
            Some(Value::Object(o)) => {
                if let Some(Value::String(m)) = o.get("message") {
                    return m.clone();
                }
            }
            _ => {}
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "(empty response body)".to_string()
    } else {
        trimmed.to_string()
    }
}

fn status_error(status: StatusCode, body: &str) -> anyhow::Error {
    let msg = error_message(body);
    if status == StatusCode::UNAUTHORIZED {
        coded(
            EXIT_AUTH,
            format!("{status}: {msg} — run: aciddog login <user>"),
        )
    } else if status == StatusCode::FORBIDDEN && msg.contains("agent's grant") {
        // A scoped agent capability hit its boundary. Say so plainly: this is
        // not a transient failure and not a re-login — retrying or reaching
        // for another route is the wrong response.
        coded(
            EXIT_API,
            format!(
                "{status}: {msg} — your API grant does not reach this; report it, don't route around it"
            ),
        )
    } else if status == StatusCode::SERVICE_UNAVAILABLE && msg.contains("taskd_unavailable") {
        coded(
            EXIT_API,
            format!(
                "{status}: the aciddog-task daemon is offline (start it with `aciddog-task daemon`)"
            ),
        )
    } else {
        coded(EXIT_API, format!("{status}: {msg}"))
    }
}

/// Unwrap a bridge/forge response: non-2xx or `{ok:false}` → error; a forge
/// `{ok:true, data}` envelope → the data; anything else → the raw JSON body.
async fn unwrap_response(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(status_error(status, &text));
    }
    Ok(unwrap_body(&text))
}

pub fn unwrap_body(text: &str) -> Value {
    if text.trim().is_empty() {
        return Value::Null;
    }
    match serde_json::from_str::<Value>(text) {
        Ok(v) => match v.get("ok") {
            Some(Value::Bool(true)) => v.get("data").cloned().unwrap_or(Value::Null),
            _ => v,
        },
        Err(_) => Value::String(text.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_message_shapes() {
        assert_eq!(error_message(r#"{"ok":false,"error":"nope"}"#), "nope");
        assert_eq!(
            error_message(r#"{"error":{"code":"bad","message":"broken"}}"#),
            "broken"
        );
        assert_eq!(error_message("plain text"), "plain text");
        assert_eq!(error_message(""), "(empty response body)");
    }

    #[test]
    fn unwrap_body_shapes() {
        // forge envelope → data
        assert_eq!(
            unwrap_body(r#"{"ok":true,"data":{"a":1}}"#),
            serde_json::json!({"a":1})
        );
        // envelope without data (mutations)
        assert_eq!(unwrap_body(r#"{"ok":true}"#), Value::Null);
        // raw bridge body passes through
        assert_eq!(
            unwrap_body(r#"{"workspace_id":"w"}"#),
            serde_json::json!({"workspace_id":"w"})
        );
        assert_eq!(unwrap_body(""), Value::Null);
    }

    #[test]
    fn ws_url_scheme_and_token() {
        let c = Client::new("http://h:1".into(), String::new(), Some("T".into()), 30).unwrap();
        assert_eq!(c.ws_url("/api/ws"), "ws://h:1/api/ws?token=T");
        let c = Client::new("https://h".into(), String::new(), None, 30).unwrap();
        assert_eq!(c.ws_url("/api/ws"), "wss://h/api/ws");
    }
}
