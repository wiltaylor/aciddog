//! `webui` — a tiny CLI agents (and any program) use to drive the aciddog-web UI.
//!
//!   webui open <url>     open <url> as a web tab in the caller's workspace
//!
//! It talks to the bridge's local agent socket ($WEBUI_AGENT_SOCK, default
//! ~/.webui/agent.sock). Also usable as the default browser: `webui open <url>`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

#[path = "../agentsock.rs"]
mod agentsock;
use agentsock::agent_socket_path as socket_path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // Print (and ensure) the X display for the caller's workspace, e.g. ":3".
        Some("display") => {
            let workspace_id = std::env::var("HERDR_WORKSPACE_ID").unwrap_or_default();
            let msg = format!(
                "{{\"cmd\":\"display\",\"workspace_id\":{}}}\n",
                json_str(&workspace_id),
            );
            match query(&msg) {
                Ok(reply) => {
                    // reply is {"display":":N"} — extract the value.
                    if let Some(d) = extract_display(&reply) {
                        println!("{d}");
                    }
                }
                Err(e) => {
                    eprintln!("webui: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("open") => {
            let Some(url) = args.get(1) else {
                eprintln!("usage: webui open <url>");
                std::process::exit(2);
            };
            // Claude Code's browser-flow OAuth URL redirects to a localhost
            // callback, which the user's host browser can never deliver back
            // into this container. Rewrite it to the paste-code callback and
            // exit non-zero: the failed "launch" makes Claude fall back to the
            // manual paste-code flow, which reuses the same PKCE state — so
            // the tab we open is the very URL Claude then prints.
            let rewritten = rewrite_claude_oauth(url);
            let url = rewritten.as_deref().unwrap_or(url);
            let workspace_id = std::env::var("HERDR_WORKSPACE_ID").unwrap_or_default();
            let msg = format!(
                "{{\"cmd\":\"open_url\",\"workspace_id\":{},\"url\":{}}}\n",
                json_str(&workspace_id),
                json_str(url),
            );
            match send(&msg) {
                Ok(()) if rewritten.is_some() => {
                    println!(
                        "opened {url} in the web UI; reporting failure so the CLI falls back to code entry"
                    );
                    std::process::exit(1);
                }
                Ok(()) => println!("opened {url} in the web UI"),
                Err(e) => {
                    eprintln!("webui: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("usage: webui <open <url> | display>");
            std::process::exit(2);
        }
    }
}

/// Detect a Claude Code browser-flow OAuth authorize URL (Claude/Anthropic
/// host, `oauth/authorize` path, localhost `redirect_uri`) and return it with
/// the `redirect_uri` swapped for the paste-code callback. That reproduces the
/// URL Claude prints in its manual fallback (verified: the fallback reuses the
/// same `state`/`code_challenge`; only `redirect_uri` differs). Everything
/// else — other params, their order — is preserved. None = open unchanged.
fn rewrite_claude_oauth(raw: &str) -> Option<String> {
    const CODE_CALLBACK: &str = "https://platform.claude.com/oauth/code/callback";
    let url = url::Url::parse(raw).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let claude_host = matches!(
        host.as_str(),
        "claude.ai"
            | "www.claude.ai"
            | "claude.com"
            | "www.claude.com"
            | "console.anthropic.com"
            | "platform.claude.com"
    );
    if !claude_host || !url.path().contains("/oauth/authorize") {
        return None;
    }
    let redirect = url
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .map(|(_, v)| v.into_owned())?;
    let target = url::Url::parse(&redirect).ok()?;
    let is_local = match target.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !is_local {
        return None;
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut out = url;
    {
        let mut qp = out.query_pairs_mut();
        qp.clear();
        for (k, v) in &pairs {
            qp.append_pair(
                k,
                if k == "redirect_uri" {
                    CODE_CALLBACK
                } else {
                    v
                },
            );
        }
    }
    Some(out.to_string())
}

/// Send a request line and read one response line back.
fn query(msg: &str) -> Result<String, String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot reach the web UI at {} ({e})", path.display()))?;
    stream
        .write_all(msg.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(|e| format!("read failed: {e}"))?;
    Ok(line)
}

fn extract_display(reply: &str) -> Option<String> {
    // parse {"display":":N"} → ":N"
    let after_key = &reply[reply.find("\"display\"")? + "\"display\"".len()..];
    let after_colon = &after_key[after_key.find(':')? + 1..];
    let after_q1 = &after_colon[after_colon.find('"')? + 1..];
    let value = &after_q1[..after_q1.find('"')?];
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn send(msg: &str) -> Result<(), String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot reach the web UI at {} ({e})", path.display()))?;
    stream
        .write_all(msg.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;
    Ok(())
}

/// Minimal JSON string encoding (avoids pulling serde into the CLI).
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::rewrite_claude_oauth;

    // Captured verbatim from claude 2.1.207's $BROWSER invocation.
    const BROWSER_FLOW: &str = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=http%3A%2F%2Flocalhost%3A35425%2Fcallback&scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference+user%3Asessions%3Aclaude_code+user%3Amcp_servers+user%3Afile_upload&code_challenge=03MAmZ3V9WN8SnyXrcPQKwi8Xvtsh4IGmmJdXkAN5D8&code_challenge_method=S256&state=a5giR-tfE0prJZgYY0VCb7hw5QzvHPf9aipWM8wgS3o";
    // What claude then prints as its manual fallback: identical except redirect_uri.
    const MANUAL_FLOW: &str = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference+user%3Asessions%3Aclaude_code+user%3Amcp_servers+user%3Afile_upload&code_challenge=03MAmZ3V9WN8SnyXrcPQKwi8Xvtsh4IGmmJdXkAN5D8&code_challenge_method=S256&state=a5giR-tfE0prJZgYY0VCb7hw5QzvHPf9aipWM8wgS3o";

    #[test]
    fn rewrites_localhost_redirect_to_the_code_callback() {
        assert_eq!(
            rewrite_claude_oauth(BROWSER_FLOW).as_deref(),
            Some(MANUAL_FLOW)
        );
    }

    #[test]
    fn manual_flow_url_passes_through() {
        assert_eq!(rewrite_claude_oauth(MANUAL_FLOW), None);
    }

    #[test]
    fn unrelated_urls_pass_through() {
        for u in [
            "https://github.com/login/device",
            "https://claude.com/chat/abc",
            "https://docs.claude.com/en/docs/claude-code",
            // localhost redirect, but not a Claude/Anthropic host
            "https://accounts.example.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1234%2Fcb",
            // Claude oauth path but no redirect_uri param
            "https://claude.ai/oauth/authorize?x=1",
            "not a url",
        ] {
            assert_eq!(rewrite_claude_oauth(u), None, "{u}");
        }
    }

    #[test]
    fn loopback_ip_redirects_also_match() {
        let u = "https://console.anthropic.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A9999%2Fcallback&state=s";
        let out = rewrite_claude_oauth(u).unwrap();
        assert!(out
            .contains("redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback"));
        assert!(out.ends_with("&state=s"));
    }
}
