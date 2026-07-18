//! Bridge proxy for the aciddog-model (local AI models) daemon. Mirrors
//! `env_control.rs`: an allowlisted admin passthrough for the web UI's Local
//! models panel, plus the blob endpoint targets `curl` during weight
//! transfers — the daemon caches OCI blobs locally and the bridge re-serves
//! them over HTTP with Range support, authenticated by a job-scoped token
//! (registry credentials never leave the daemon).

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::{auth::AuthUser, config::Config, error::ApiError, routes::AppState};

async fn raw_call(cfg: &Config, auth: &str, method: &str, params: Value) -> Result<Value> {
    let stream = UnixStream::connect(&cfg.model_sock)
        .await
        .with_context(|| format!("connect model daemon at {}", cfg.model_sock.display()))?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(
            format!(
                "{}\n",
                json!({"id":1,"method":method,"params":params,"auth":auth})
            )
            .as_bytes(),
        )
        .await?;
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        anyhow::bail!(
            "{}",
            error["message"].as_str().unwrap_or("model daemon error")
        )
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

/// Administrator call (token from `cfg.model_admin_token`).
pub(crate) async fn call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    let auth = tokio::fs::read_to_string(&cfg.model_admin_token)
        .await
        .with_context(|| format!("read {}", cfg.model_admin_token.display()))?;
    raw_call(cfg, auth.trim(), method, params).await
}

const ADMIN_METHODS: &[&str] = &[
    "info",
    "target.list",
    "target.probe",
    "runner.list",
    "model.list",
    "model.installed",
    "model.gc",
    "regcred.save",
    "regcred.list",
    "regcred.delete",
    "regcred.assign",
    "registry.save",
    "registry.list",
    "registry.delete",
    "pull.start",
    "pull.list",
    "pull.get",
    "pull.cancel",
    "pull.retry",
    "deploy.create",
    "deploy.list",
    "deploy.status",
    "deploy.logs",
    "deploy.destroy",
];

/// Methods that kick off a pull on a remote target and therefore need the
/// bridge-reachable blob base URL injected.
const BLOB_URL_METHODS: &[&str] = &["pull.start", "pull.retry", "deploy.create"];

#[derive(Deserialize)]
pub struct AdminReq {
    method: String,
    #[serde(default)]
    params: Value,
}

pub async fn admin_call(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AdminReq>,
) -> Result<Json<Value>, ApiError> {
    if !ADMIN_METHODS.contains(&req.method.as_str()) {
        return Err(ApiError::bad_request("unsupported model method"));
    }
    let mut params = req.params;
    // Tell the daemon where targets can fetch blobs from, unless the caller
    // (or the daemon's own config) already knows better.
    if BLOB_URL_METHODS.contains(&req.method.as_str()) && params.get("blob_base_url").is_none() {
        if let Some(url) = blob_base_url(&state.cfg).await {
            if let Some(map) = params.as_object_mut() {
                map.insert("blob_base_url".into(), json!(url));
            }
        }
    }
    call(&state.cfg, &req.method, params)
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(format!("model daemon: {e:#}")))
}

/// The URL targets can reach this bridge on: explicit config override, else
/// the public tunnel URL, else the bind address (fine on a LAN bind).
pub(crate) async fn blob_base_url(cfg: &Config) -> Option<String> {
    if let Some(url) = &cfg.model_blob_base_url {
        return Some(url.clone());
    }
    if let Ok(url) = tokio::fs::read_to_string(&cfg.tunnel_url_file).await {
        let url = url.trim();
        if !url.is_empty() {
            return Some(url.to_string());
        }
    }
    Some(format!("http://{}", cfg.addr))
}

/// `GET /api/model/blob/{digest}` — mounted OUTSIDE `AuthUser` (webhook
/// precedent): the caller is `curl` on a model target holding a job-scoped
/// bearer token, not a forge JWT. The daemon validates the token + digest
/// over the unix socket; the bytes stream straight from the daemon's cache
/// file, never through the socket. Single-range `bytes=N-` supported so
/// `curl -C -` can resume multi-GB downloads.
pub async fn blob_handler(
    Path(digest): Path<String>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return (StatusCode::UNAUTHORIZED, "missing bearer token").into_response();
    };
    if !valid_digest(&digest) {
        return (StatusCode::BAD_REQUEST, "invalid digest").into_response();
    }
    let authorized = call(
        &state.cfg,
        "blob.authorize",
        json!({"token": token, "digest": digest}),
    )
    .await;
    let info = match authorized {
        Ok(info) => info,
        Err(error) => {
            tracing::warn!("blob request rejected: {error:#}");
            return (StatusCode::FORBIDDEN, "blob token rejected").into_response();
        }
    };
    let (Some(path), Some(size)) = (info["path"].as_str(), info["size"].as_u64()) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "bad daemon reply").into_response();
    };
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!("blob open failed: {error}");
            return (StatusCode::NOT_FOUND, "blob not available").into_response();
        }
    };
    let offset = range_offset(&headers, size);
    let Some(offset) = offset else {
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            "range out of bounds",
        )
            .into_response();
    };
    if offset > 0 && file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "seek failed").into_response();
    }
    let remaining = size - offset;
    let stream = async_stream::stream! {
        let mut left = remaining;
        let mut buf = vec![0u8; 256 * 1024];
        while left > 0 {
            let want = buf.len().min(left as usize);
            match file.read(&mut buf[..want]).await {
                Ok(0) => break,
                Ok(n) => {
                    left -= n as u64;
                    yield Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&buf[..n]));
                }
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    };
    let mut response = Response::builder()
        .status(if offset > 0 {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, remaining)
        .header(header::ACCEPT_RANGES, "bytes");
    if offset > 0 {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {offset}-{}/{size}", size - 1),
        );
    }
    response
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "response").into_response())
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn valid_digest(digest: &str) -> bool {
    digest
        .strip_prefix("sha256:")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `Range: bytes=N-` → Some(N); no header → Some(0); unsupported/invalid
/// forms → Some(0) (serve the whole blob); N beyond EOF → None (416).
fn range_offset(headers: &HeaderMap, size: u64) -> Option<u64> {
    let Some(value) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return Some(0);
    };
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Some(0);
    };
    let Some((start, end)) = spec.split_once('-') else {
        return Some(0);
    };
    if !end.is_empty() {
        // Only open-ended ranges are supported; serve the full blob.
        return Some(0);
    }
    match start.parse::<u64>() {
        Ok(offset) if offset < size => Some(offset),
        Ok(offset) if offset == size && size > 0 => None,
        Ok(_) => None,
        Err(_) => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_validate() {
        assert!(valid_digest("sha256:abc123"));
        assert!(!valid_digest("sha256:"));
        assert!(!valid_digest("md5:abc"));
        assert!(!valid_digest("sha256:../etc"));
    }

    #[test]
    fn range_offsets_parse() {
        let mut headers = HeaderMap::new();
        assert_eq!(range_offset(&headers, 100), Some(0));
        headers.insert(header::RANGE, "bytes=42-".parse().unwrap());
        assert_eq!(range_offset(&headers, 100), Some(42));
        assert_eq!(range_offset(&headers, 42), None);
        headers.insert(header::RANGE, "bytes=0-10".parse().unwrap());
        assert_eq!(range_offset(&headers, 100), Some(0));
        headers.insert(header::RANGE, "bytes=nope-".parse().unwrap());
        assert_eq!(range_offset(&headers, 100), Some(0));
    }
}
