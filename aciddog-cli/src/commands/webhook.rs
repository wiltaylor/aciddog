use anyhow::{Context, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::cli::WebhookCmd;
use crate::client::{Ctx, error_message};
use crate::commands::{from_content, resolve_ws};
use crate::output::{EXIT_API, coded};

/// Deliver a payload to `/api/webhook/{workspace}/{hook}`. The route is
/// authenticated by the hook's own secret — never the forge JWT — so this
/// deliberately builds a bare request without the Bearer header.
pub async fn run(ctx: &Ctx, cmd: WebhookCmd) -> Result<()> {
    let WebhookCmd::Send {
        workspace,
        hook,
        body,
        hook_token,
        sign_secret_file,
        event,
    } = cmd;
    let ws = resolve_ws(ctx, &Some(workspace)).await?;
    let payload = from_content(&body)?;

    let url = ctx.client.url(&format!("/api/webhook/{ws}/{hook}"));
    let http = reqwest::Client::new();
    let mut req = http
        .post(&url)
        .header("content-type", "application/json")
        .body(payload.clone());
    match (hook_token, sign_secret_file) {
        (Some(t), None) => {
            req = req.header("x-webhook-token", t);
        }
        (None, Some(f)) => {
            let secret =
                std::fs::read_to_string(&f).with_context(|| format!("failed to read {f}"))?;
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.trim().as_bytes())
                .context("invalid HMAC secret")?;
            mac.update(payload.as_bytes());
            let sig = hex::encode(mac.finalize().into_bytes());
            req = req.header("x-hub-signature-256", format!("sha256={sig}"));
        }
        _ => anyhow::bail!("pass exactly one of --hook-token or --sign-secret-file"),
    }
    if let Some(e) = event {
        req = req.header("x-github-event", e);
    }
    let resp = req.send().await.context("webhook delivery failed")?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(coded(
            EXIT_API,
            format!("{status}: {}", error_message(&text)),
        ));
    }
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(())
}
