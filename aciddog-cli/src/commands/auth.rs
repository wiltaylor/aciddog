use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::client::{
    Ctx, StoredToken, delete_stored_token, load_stored_token, now_unix, save_stored_token,
};
use crate::commands::emit;
use crate::output::{EXIT_AUTH, coded, print_json};

/// `aciddog status` — the discovery entry point: bridge reachability, auth
/// mode, and the stored token's state. Never sends auth.
pub async fn status(ctx: &Ctx) -> Result<()> {
    let health = ctx.client.get("/api/health", &[]).await?;
    let auth_enabled = health
        .get("auth_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let stored = load_stored_token(&ctx.dirs);
    let token_state = match (&ctx.client.token, &stored) {
        (Some(_), _) if std::env::var("ACIDDOG_TOKEN").is_ok() => "env",
        (Some(_), Some(s)) if s.expires_at > now_unix() => "stored",
        (Some(_), _) => "flag",
        (None, Some(s)) if s.url != ctx.client.base => "stored-for-other-url",
        (None, Some(s)) if s.expires_at != 0 && s.expires_at <= now_unix() => "expired",
        (None, Some(_)) => "stored",
        (None, None) => "none",
    };
    let out = json!({
        "url": ctx.client.base,
        "reachable": true,
        "auth_enabled": auth_enabled,
        "token": token_state,
        "health": health,
    });
    if ctx.json {
        print_json(&out);
    } else {
        println!("bridge:       {}", ctx.client.base);
        println!("reachable:    yes");
        println!(
            "auth:         {}",
            if auth_enabled {
                "enabled"
            } else {
                "open mode (no login needed)"
            }
        );
        println!("token:        {token_state}");
        if auth_enabled && ctx.client.token.is_none() {
            println!("hint:         run `aciddog login <user>`");
        }
    }
    Ok(())
}

/// `aciddog login <user>` — POST /api/auth/login, store the token 0600.
pub async fn login(
    ctx: &Ctx,
    user: &str,
    password: Option<String>,
    password_stdin: bool,
) -> Result<()> {
    let password = match (password, password_stdin) {
        (Some(p), _) => p,
        (None, true) => {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line.trim_end_matches(['\r', '\n']).to_string()
        }
        (None, false) => anyhow::bail!(
            "no password: pass --password, set $ACIDDOG_PASSWORD, or use --password-stdin"
        ),
    };
    let (status, _headers, body) = ctx
        .client
        .raw(
            reqwest::Method::POST,
            "/api/auth/login",
            Some(json!({"username": user, "password": password})),
        )
        .await?;
    if status == reqwest::StatusCode::NOT_FOUND {
        // Contract: 404 = auth is disabled (open mode) — not an error.
        delete_stored_token(&ctx.dirs);
        println!("auth is disabled on this bridge — no login needed");
        return Ok(());
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(coded(EXIT_AUTH, "invalid username or password"));
    }
    if !status.is_success() {
        anyhow::bail!("{status}: {}", crate::client::error_message(&body));
    }
    let v: Value = serde_json::from_str(&body).context("login response is not JSON")?;
    let data = v.get("data").cloned().unwrap_or(v);
    let token = data
        .get("token")
        .and_then(|t| t.as_str())
        .context("login response has no token")?
        .to_string();
    let expires_at = data.get("expires_at").and_then(|e| e.as_u64()).unwrap_or(0);
    save_stored_token(
        &ctx.dirs,
        &StoredToken {
            url: ctx.client.base.clone(),
            user: user.to_string(),
            token,
            expires_at,
        },
    )?;
    if ctx.json {
        print_json(&json!({"user": user, "expires_at": expires_at}));
    } else {
        println!("logged in as {user} (token stored, expires_at {expires_at})");
    }
    Ok(())
}

pub fn logout(ctx: &Ctx) -> Result<()> {
    delete_stored_token(&ctx.dirs);
    println!("logged out (stored token removed)");
    Ok(())
}

pub async fn whoami(ctx: &Ctx) -> Result<()> {
    let claims = ctx.client.get("/api/auth/me", &[]).await?;
    emit(ctx, &claims);
    Ok(())
}
