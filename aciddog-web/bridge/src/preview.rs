//! Transparent-ish reverse proxy for previewing web apps, mounted at
//! `/preview/{*target}` on the bridge (formerly the standalone `previewproxy`
//! binary behind an nginx `auth_request`).
//!
//! The web UI loads `/preview/<absolute target url>/...` in an iframe. This proxy
//! strips the `/preview/` prefix, forwards the request to the target with the
//! target's own Host (so the app is unaware it's being proxied), then on the way
//! back removes frame-blocking headers and rewrites HTML/CSS URLs so links,
//! assets, and redirects stay inside `/preview/...`.
//!
//! Auth: iframe subresources can't carry a Bearer header, so the whole subtree
//! is gated on the path-scoped `herdr_preview` cookie minted by
//! `POST /api/preview/session` after a forge login (validated in-handler here).
//!
//! Pragmatic by design: great for static/simple sites (the bundled nginx test
//! site); complex SPAs (client-side routing, XHR to root paths) and WebSockets
//! are out of scope.

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use reqwest::redirect::Policy;

use crate::auth;
use crate::routes::{AppState, PREVIEW_COOKIE};

const PREVIEW_PREFIX: &str = "/preview/";
const MAX_BODY: usize = 32 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Previewing apps running *inside* the container (localhost:3000 etc.) is the
/// main use case, so loopback/RFC1918 targets are allowed unless
/// `PREVIEW_ALLOW_PRIVATE` is explicitly turned off. Link-local (cloud
/// metadata) is always blocked.
fn allow_private() -> bool {
    static ALLOW: OnceLock<bool> = OnceLock::new();
    *ALLOW.get_or_init(|| {
        !matches!(
            std::env::var("PREVIEW_ALLOW_PRIVATE")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// SSRF policy for one resolved address.
fn ip_allowed(ip: IpAddr, allow_private: bool) -> Result<(), &'static str> {
    let v4 = match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    if let Some(v4) = v4 {
        if v4.is_link_local() {
            return Err("link-local address (metadata range) is blocked");
        }
        if v4.is_unspecified() || v4.is_broadcast() {
            return Err("non-routable address is blocked");
        }
        if !allow_private && (v4.is_private() || v4.is_loopback()) {
            return Err("private address blocked (PREVIEW_ALLOW_PRIVATE is off)");
        }
    } else if let IpAddr::V6(v6) = ip {
        if (v6.segments()[0] & 0xffc0) == 0xfe80 {
            return Err("link-local address is blocked");
        }
        if v6.is_unspecified() {
            return Err("non-routable address is blocked");
        }
        let unique_local = (v6.segments()[0] & 0xfe00) == 0xfc00;
        if !allow_private && (v6.is_loopback() || unique_local) {
            return Err("private address blocked (PREVIEW_ALLOW_PRIVATE is off)");
        }
    }
    Ok(())
}

/// Resolve the target host, apply the SSRF policy to *every* address, and
/// return a socket address to pin the connection to (defeats DNS rebinding —
/// the checked address is the one reqwest connects to).
async fn checked_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("cannot resolve {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("cannot resolve {host}: no addresses"));
    }
    let allow = allow_private();
    for addr in &addrs {
        ip_allowed(addr.ip(), allow).map_err(|reason| format!("{host}: {reason}"))?;
    }
    Ok(addrs[0])
}

/// One client per request so the connection is pinned to the address we just
/// checked (`resolve` overrides DNS for that host).
fn client_for(host: &str, addr: SocketAddr) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .user_agent("aciddog-preview")
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .resolve(host, addr)
        .build()
}

pub async fn handle(State(state): State<AppState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();

    // Gate on the path-scoped preview cookie (open mode: no secret → allowed).
    if state.cfg.jwt_secret.is_some() {
        let cookies = parts
            .headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let authed =
            cookie_value(cookies, PREVIEW_COOKIE).is_some_and(|t| auth::check(&state.cfg, &t));
        if !authed {
            return (
                StatusCode::UNAUTHORIZED,
                "preview session expired; log in again",
            )
                .into_response();
        }
    }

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

    // SSRF gate: resolve the host, vet every address, pin the connection.
    let Some(host) = url.host_str().map(str::to_string) else {
        return (StatusCode::BAD_REQUEST, format!("bad target url: {target}")).into_response();
    };
    let port = url.port_or_known_default().unwrap_or(80);
    let addr = match checked_addr(&host, port).await {
        Ok(a) => a,
        Err(reason) => return (StatusCode::FORBIDDEN, reason).into_response(),
    };
    let client = match client_for(&host, addr) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("client build failed: {e}"),
            )
                .into_response()
        }
    };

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

    let upstream = client
        .request(parts.method.clone(), url.clone())
        .headers(req_headers)
        .body(body_bytes.to_vec())
        .send()
        .await;

    let resp = match upstream {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("preview fetch failed: {e}"),
            )
                .into_response()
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
        rewrite_html(&String::from_utf8_lossy(&raw), &scheme, &authority)
            .into_bytes()
            .into()
    } else if content_type.contains("text/css") {
        rewrite_css(&String::from_utf8_lossy(&raw), &scheme, &authority)
            .into_bytes()
            .into()
    } else {
        raw
    };

    build_response(status, &resp_headers, &scheme, &authority, out_body)
}

fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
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
                    if let (Ok(hn), Ok(hv)) = (
                        HeaderName::from_bytes(b"location"),
                        HeaderValue::from_str(&mapped),
                    ) {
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
    for skip in [
        "data:",
        "mailto:",
        "javascript:",
        "tel:",
        "blob:",
        "about:",
        "#",
    ] {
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
                if desc.is_empty() {
                    u
                } else {
                    format!("{u} {desc}")
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_target_adds_scheme_and_repairs_collapsed_slashes() {
        assert_eq!(normalize_target("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_target("http://a/b"), "http://a/b");
        assert_eq!(normalize_target("https://a/b"), "https://a/b");
        // nginx may collapse // — repair it
        assert_eq!(normalize_target("http:/a/b"), "http://a/b");
        assert_eq!(normalize_target("https:/a/b"), "https://a/b");
    }

    #[test]
    fn map_url_maps_navigable_urls_under_preview() {
        let s = "http";
        let a = "app:3000";
        assert_eq!(
            map_url("http://other/x", s, a),
            Some("/preview/http://other/x".into())
        );
        assert_eq!(
            map_url("//cdn/x.js", s, a),
            Some("/preview/http://cdn/x.js".into())
        );
        assert_eq!(
            map_url("/assets/x.css", s, a),
            Some("/preview/http://app:3000/assets/x.css".into())
        );
        // relative URLs already resolve under /preview/ — leave them alone
        assert_eq!(map_url("img/logo.png", s, a), None);
        // non-navigable schemes and anchors are left alone
        for u in [
            "data:image/png;base64,xx",
            "mailto:x@y",
            "javascript:void(0)",
            "#top",
            "",
        ] {
            assert_eq!(map_url(u, s, a), None, "{u}");
        }
    }

    #[test]
    fn rewrite_html_rewrites_attrs_and_srcset() {
        let html = r#"<a href="/x">x</a><img srcset="/a.png 1x, http://cdn/b.png 2x"><p data-note="/keep">t</p>"#;
        let out = rewrite_html(html, "http", "app");
        assert!(out.contains(r#"href="/preview/http://app/x""#), "{out}");
        assert!(out.contains("/preview/http://app/a.png 1x"), "{out}");
        assert!(out.contains("/preview/http://cdn/b.png 2x"), "{out}");
    }

    #[test]
    fn rewrite_css_rewrites_url_calls() {
        let css = r#"body { background: url('/bg.png'); } .x { background: url(data:image/gif;base64,x); }"#;
        let out = rewrite_css(css, "https", "app");
        assert!(out.contains("url('/preview/https://app/bg.png')"), "{out}");
        assert!(out.contains("url(data:image/gif;base64,x)"), "{out}");
    }

    #[test]
    fn ip_policy_always_blocks_link_local() {
        for allow_private in [true, false] {
            assert!(ip_allowed("169.254.169.254".parse().unwrap(), allow_private).is_err());
            assert!(ip_allowed("169.254.0.1".parse().unwrap(), allow_private).is_err());
            assert!(ip_allowed("fe80::1".parse().unwrap(), allow_private).is_err());
            // v4-mapped v6 can't smuggle the metadata range through
            assert!(ip_allowed("::ffff:169.254.169.254".parse().unwrap(), allow_private).is_err());
            assert!(ip_allowed("0.0.0.0".parse().unwrap(), allow_private).is_err());
        }
    }

    #[test]
    fn ip_policy_gates_private_ranges_on_the_flag() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "::1",
            "fd00::1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(
                ip_allowed(ip, true).is_ok(),
                "{ip} should pass with private allowed"
            );
            assert!(
                ip_allowed(ip, false).is_err(),
                "{ip} should fail with private blocked"
            );
        }
        // public addresses always pass
        for ip in ["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(ip_allowed(ip, false).is_ok(), "{ip}");
        }
    }
}
