use anyhow::{Context, Result};
use reqwest::Method;
use serde_json::Value;

use crate::client::Ctx;
use crate::commands::arg_content;
use crate::output::{EXIT_API, EXIT_AUTH, coded};

/// `aciddog api <METHOD> <PATH> [BODY]` — the escape hatch: any bridge route,
/// raw response (no envelope unwrapping). Auth rides along like every other
/// command; exit codes follow the standard mapping.
pub async fn run(
    ctx: &Ctx,
    method: &str,
    path: &str,
    body: Option<&str>,
    include: bool,
) -> Result<()> {
    let method = Method::from_bytes(method.to_uppercase().as_bytes())
        .with_context(|| format!("invalid HTTP method {method:?}"))?;
    if !path.starts_with('/') {
        anyhow::bail!("path must start with / (e.g. /api/state)");
    }
    let body = match body {
        None => None,
        Some(b) => {
            let raw = arg_content(b)?;
            let v: Value = serde_json::from_str(&raw)
                .with_context(|| "body is not valid JSON (use @file or - for stdin)")?;
            Some(v)
        }
    };
    let (status, headers, text) = ctx.client.raw(method, path, body).await?;
    if include {
        println!("{status}");
        for (k, v) in headers.iter() {
            println!("{k}: {}", v.to_str().unwrap_or("<binary>"));
        }
        println!();
    }
    // Pretty-print JSON bodies, pass anything else through verbatim.
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v)?),
        Err(_) => {
            if !text.is_empty() {
                println!("{text}");
            }
        }
    }
    if !status.is_success() {
        let code = if status == reqwest::StatusCode::UNAUTHORIZED {
            EXIT_AUTH
        } else {
            EXIT_API
        };
        return Err(coded(code, format!("request failed: {status}")));
    }
    Ok(())
}
