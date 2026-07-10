//! JWT verification for the bridge's own routes.
//!
//! Login and JWT *issuance* belong to forge-server (`POST /api/auth/login`,
//! keyed on `FORGE_JWT_SECRET`/`FORGE_AUTH_USERS`). The bridge only *validates*
//! those forge-issued HS256 tokens on the routes it merges into forge's router
//! — the per-pane terminal WebSocket and the preview cookie gate. It reuses
//! forge's own [`decode_token`] so validation is bit-for-bit identical.
//!
//! The browser sends the token as `Authorization: Bearer <token>` on normal
//! requests and — because `WebSocket`/`EventSource` cannot set headers — as a
//! `?token=<token>` query param. [`AuthUser`] accepts either. With no secret
//! configured the bridge is open, mirroring forge's auth-disabled mode.

use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use forge_server::auth::jwt::decode_token;

use crate::config::Config;
use crate::error::ApiError;

/// Validate a raw token string against the configured forge secret. Returns
/// `true` in open mode (no secret). Used by the terminal WS and preview gate,
/// which carry the token outside the usual Authorization header.
pub fn check(cfg: &Config, token: &str) -> bool {
    match &cfg.jwt_secret {
        Some(secret) => decode_token(token, secret, None).is_ok(),
        None => true,
    }
}

/// Extractor that proves the caller holds a valid forge JWT. Rejects with 401.
/// Open (always allows) when auth is disabled.
pub struct AuthUser;

impl<S> FromRequestParts<S> for AuthUser
where
    S: Send + Sync,
    Arc<Config>: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let cfg = Arc::<Config>::from_ref(state);
        let Some(secret) = cfg.jwt_secret.as_deref() else {
            return Ok(AuthUser); // open mode
        };
        let token = bearer_token(parts).or_else(|| query_token(parts));
        let token = token.ok_or_else(ApiError::unauthorized)?;
        decode_token(&token, secret, None).map_err(|_| ApiError::unauthorized())?;
        Ok(AuthUser)
    }
}

fn bearer_token(parts: &Parts) -> Option<String> {
    let header = parts.headers.get(axum::http::header::AUTHORIZATION)?;
    let value = header.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .map(|s| s.trim().to_string())
}

fn query_token(parts: &Parts) -> Option<String> {
    query_param(parts.uri.query()?, "token")
}

/// Extract one percent-decoded value from a raw query string.
pub fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
            return Some(urldecode(v));
        }
    }
    None
}

/// Minimal percent-decoding — JWTs are URL-safe apart from the padding-free
/// base64 alphabet, but decode `%xx` and `+` defensively anyway.
fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(hi * 16 + lo);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urldecode_handles_percent_plus_and_garbage() {
        assert_eq!(urldecode("plain"), "plain");
        assert_eq!(urldecode("a%20b"), "a b");
        assert_eq!(urldecode("a+b"), "a b");
        assert_eq!(urldecode("%41%42"), "AB");
        // malformed escapes pass through untouched
        assert_eq!(urldecode("%zz"), "%zz");
        assert_eq!(urldecode("%4"), "%4");
        assert_eq!(urldecode(""), "");
    }

    #[test]
    fn query_param_matches_whole_keys_only() {
        assert_eq!(query_param("token=abc", "token"), Some("abc".into()));
        assert_eq!(
            query_param("a=1&token=abc&b=2", "token"),
            Some("abc".into())
        );
        assert_eq!(query_param("token=1&auth=xyz", "auth"), Some("xyz".into()));
        // a longer key must not match a shorter one
        assert_eq!(query_param("xtoken=1", "token"), None);
        assert_eq!(query_param("tokenx=1", "token"), None);
        assert_eq!(query_param("", "token"), None);
        // percent-decoding applies
        assert_eq!(query_param("auth=a%2Bb", "auth"), Some("a+b".into()));
    }
}
