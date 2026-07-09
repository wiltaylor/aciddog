//! Single-user login + JWT verification.
//!
//! Tokens are HS256, signed with the secret from [`Config`]. The browser sends
//! them as `Authorization: Bearer <token>` on normal requests, and — because
//! `EventSource` cannot set headers — as a `?token=<token>` query param on the
//! SSE endpoint. [`AuthUser`] accepts either.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::ApiError;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub exp: usize,
}

/// Mint a token for `user`; returns `(token, expiry_unix_seconds)`.
pub fn issue(cfg: &Config, user: &str) -> Result<(String, u64), ApiError> {
    let now = now_secs();
    let exp = now + cfg.token_ttl_secs;
    let claims = Claims {
        sub: user.to_string(),
        exp: exp as usize,
    };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(&cfg.jwt_secret),
    )
    .map_err(|e| ApiError::internal(format!("token signing failed: {e}")))?;
    Ok((token, exp))
}

/// Validate a raw token string. Used by the nginx `auth_request` endpoints,
/// which carry the token outside the usual Authorization header.
pub fn check(cfg: &Config, token: &str) -> bool {
    verify(cfg, token).is_ok()
}

fn verify(cfg: &Config, token: &str) -> Result<Claims, ApiError> {
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(&cfg.jwt_secret),
        &Validation::default(),
    )
    .map(|data| data.claims)
    .map_err(|_| ApiError::unauthorized())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Extractor that proves the caller holds a valid token. Rejects with 401.
/// (Single-user system — the subject is always the configured user, so the
/// claims themselves carry no information worth keeping.)
pub struct AuthUser;

#[axum::async_trait]
impl<S> FromRequestParts<S> for AuthUser
where
    S: Send + Sync,
    Arc<Config>: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let cfg = Arc::<Config>::from_ref(state);
        let token = bearer_token(parts).or_else(|| query_token(parts));
        let token = token.ok_or_else(ApiError::unauthorized)?;
        verify(&cfg, &token)?;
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
