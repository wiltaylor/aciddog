//! Transparent-ish reverse proxy for previewing web apps inside the container.
//!
//! The web UI loads `/preview/<absolute target url>/...` in an iframe. This proxy
//! strips the `/preview/` prefix, forwards the request to the target with the
//! target's own Host (so the app is unaware it's being proxied), then on the way
//! back removes frame-blocking headers and rewrites HTML/CSS URLs so links,
//! assets, and redirects stay inside `/preview/...`.
//!
//! Pragmatic by design: great for static/simple sites (the bundled nginx test
//! site); complex SPAs (client-side routing, XHR to root paths) and WebSockets
//! are out of scope.

use std::sync::OnceLock;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use regex::Regex;
use reqwest::redirect::Policy;

const PREVIEW_PREFIX: &str = "/preview/";
const MAX_BODY: usize = 32 * 1024 * 1024;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("previewproxy=info")),
        )
        .init();

    let addr = std::env::var("PREVIEW_ADDR").unwrap_or_else(|_| "127.0.0.1:8788".to_string());
    let app = Router::new().fallback(handle);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind previewproxy");
    tracing::info!("previewproxy listening on http://{addr}");
    axum::serve(listener, app).await.expect("serve");
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(Policy::none())
            .user_agent("web-herdr-preview")
            .build()
            .expect("build client")
    })
}

async fn handle(req: Request) -> Response {
    let (parts, body) = req.into_parts();

    // Reconstruct the target URL from everything after /preview/.
    let path = parts.uri.path();
    let Some(after) = path.strip_prefix(PREVIEW_PREFIX) else {
        return (StatusCode::BAD_REQUEST, "usage: /preview/<url>").into_response();
    };
    let mut target = after.to_string();
    if let Some(q) = parts.uri.query() {
        target.push('?');
        target.push_str(q);
    }
    let target = normalize_target(&target);
    let Ok(url) = reqwest::Url::parse(&target) else {
        return (StatusCode::BAD_REQUEST, format!("bad target url: {target}")).into_response();
    };
    let scheme = url.scheme().to_string();
    let authority = url.authority().to_string();

    // Read the incoming body (needed for POST/PUT).
    let body_bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::BAD_REQUEST, "body too large").into_response(),
    };

    // Forward the request. `identity` encoding so we get text we can rewrite.
    let mut req_headers = parts.headers.clone();
    for h in ["host", "accept-encoding", "connection", "content-length"] {
        req_headers.remove(h);
    }
    req_headers.insert("accept-encoding", HeaderValue::from_static("identity"));

    let upstream = client()
        .request(parts.method.clone(), url.clone())
        .headers(req_headers)
        .body(body_bytes.to_vec())
        .send()
        .await;

    let resp = match upstream {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("preview fetch failed: {e}")).into_response()
        }
    };

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let content_type = resp_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let raw = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("preview read failed: {e}")).into_response()
        }
    };

    // Rewrite textual bodies so sub-resources & links stay under /preview/.
    let out_body: Bytes = if content_type.contains("text/html") {
        rewrite_html(&String::from_utf8_lossy(&raw), &scheme, &authority).into_bytes().into()
    } else if content_type.contains("text/css") {
        rewrite_css(&String::from_utf8_lossy(&raw), &scheme, &authority).into_bytes().into()
    } else {
        raw
    };

    build_response(status, &resp_headers, &scheme, &authority, out_body)
}

/// Ensure a scheme and repair `http:/host` if `//` got collapsed upstream.
fn normalize_target(t: &str) -> String {
    let repaired = if t.starts_with("http:/") && !t.starts_with("http://") {
        t.replacen("http:/", "http://", 1)
    } else if t.starts_with("https:/") && !t.starts_with("https://") {
        t.replacen("https:/", "https://", 1)
    } else {
        t.to_string()
    };
    if repaired.starts_with("http://") || repaired.starts_with("https://") {
        repaired
    } else {
        format!("http://{repaired}")
    }
}

fn build_response(
    status: StatusCode,
    src_headers: &reqwest::header::HeaderMap,
    scheme: &str,
    authority: &str,
    body: Bytes,
) -> Response {
    // Headers we must not copy (frame-blocking, hop-by-hop, length/encoding we changed).
    const DROP: &[&str] = &[
        "x-frame-options",
        "content-security-policy",
        "content-security-policy-report-only",
        "content-length",
        "content-encoding",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "strict-transport-security",
    ];

    let mut headers = HeaderMap::new();
    for (name, value) in src_headers.iter() {
        let n = name.as_str().to_ascii_lowercase();
        if DROP.contains(&n.as_str()) {
            continue;
        }
        if n == "location" {
            if let Ok(v) = value.to_str() {
                if let Some(mapped) = map_url(v, scheme, authority) {
                    if let (Ok(hn), Ok(hv)) =
                        (HeaderName::from_bytes(b"location"), HeaderValue::from_str(&mapped))
                    {
                        headers.insert(hn, hv);
                    }
                    continue;
                }
            }
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            headers.insert(hn, hv);
        }
    }

    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    *resp.headers_mut() = headers;
    resp
}

/// Map one URL from the target page into a `/preview/...` URL. Returns None for
/// relative URLs (which already resolve correctly) and non-navigable schemes.
fn map_url(v: &str, scheme: &str, authority: &str) -> Option<String> {
    let vt = v.trim();
    if vt.is_empty() {
        return None;
    }
    let low = vt.to_ascii_lowercase();
    for skip in ["data:", "mailto:", "javascript:", "tel:", "blob:", "about:", "#"] {
        if low.starts_with(skip) {
            return None;
        }
    }
    if low.starts_with("http://") || low.starts_with("https://") {
        return Some(format!("/preview/{vt}"));
    }
    if vt.starts_with("//") {
        return Some(format!("/preview/{scheme}:{vt}"));
    }
    if vt.starts_with('/') {
        return Some(format!("/preview/{scheme}://{authority}{vt}"));
    }
    None
}

fn attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)(href|src|action|poster|formaction|data)\s*=\s*("|')([^"']*)("|')"#)
            .unwrap()
    })
}

fn srcset_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)srcset\s*=\s*("|')([^"']*)("|')"#).unwrap())
}

fn css_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)url\(\s*("|'|)([^"')]+)("|'|)\s*\)"#).unwrap())
}

fn rewrite_html(html: &str, scheme: &str, authority: &str) -> String {
    // Attributes.
    let step1 = attr_re().replace_all(html, |c: &regex::Captures| {
        let attr = &c[1];
        let q = &c[2];
        let val = &c[3];
        match map_url(val, scheme, authority) {
            Some(mapped) => format!("{attr}={q}{mapped}{q}"),
            None => c[0].to_string(),
        }
    });
    // srcset (comma-separated "url descriptor" entries).
    let step2 = srcset_re().replace_all(&step1, |c: &regex::Captures| {
        let q = &c[1];
        let list = &c[2];
        let mapped: Vec<String> = list
            .split(',')
            .map(|item| {
                let item = item.trim();
                let mut parts = item.splitn(2, char::is_whitespace);
                let url = parts.next().unwrap_or("");
                let desc = parts.next().unwrap_or("");
                let u = map_url(url, scheme, authority).unwrap_or_else(|| url.to_string());
                if desc.is_empty() { u } else { format!("{u} {desc}") }
            })
            .collect();
        format!("srcset={q}{}{q}", mapped.join(", "))
    });
    // Inline CSS url(...).
    rewrite_css(&step2, scheme, authority)
}

fn rewrite_css(css: &str, scheme: &str, authority: &str) -> String {
    css_url_re()
        .replace_all(css, |c: &regex::Captures| {
            let q = &c[1];
            let url = &c[2];
            match map_url(url, scheme, authority) {
                Some(mapped) => format!("url({q}{mapped}{q})"),
                None => c[0].to_string(),
            }
        })
        .into_owned()
}
