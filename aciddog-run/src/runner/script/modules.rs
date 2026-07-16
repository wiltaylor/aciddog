//! Host modules registered into script contexts. Everything is
//! capability-style: a script can only touch what its context registered.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use wscript::Module;

use crate::runner::state::AgentState;
use crate::runner::state::adapter::{defaulted_args, hook_command, materialize_asset};

use super::host::{KeyItem, LateHost, state_name};

/// Embedded extension assets handler scripts can materialize into the cache.
const ASSETS: &[(&str, &str)] = &[
    ("pi-state.ts", include_str!("../../../assets/pi-state.ts")),
    (
        "opencode-state.js",
        include_str!("../../../assets/opencode-state.js"),
    ),
];

thread_local! {
    /// Blocking host fns (wait_for, sleep_ms, state::wait) are only legal on
    /// automation/CLI threads — never on the tokio runtime that serves RPC.
    static BLOCKING_OK: Cell<bool> = const { Cell::new(false) };
}

/// Mark the current thread as allowed to call blocking script functions.
pub fn allow_blocking() {
    BLOCKING_OK.with(|f| f.set(true));
}

fn blocking_guard(what: &str) -> Result<(), String> {
    if BLOCKING_OK.with(Cell::get) {
        Ok(())
    } else {
        Err(format!(
            "{what} is only available in automate()/script run, not launch or hook mapping"
        ))
    }
}

/// Poll interval for wait loops.
const POLL: Duration = Duration::from_millis(50);

static RE_CACHE: LazyLock<Mutex<HashMap<String, Regex>>> = LazyLock::new(Default::default);

/// Compile-once regex lookup shared by `re`, `screen` and the rules
/// compiler. `Regex` clones share the compiled program.
pub fn cached_regex(pattern: &str) -> Result<Regex, String> {
    let mut cache = RE_CACHE.lock().unwrap();
    if let Some(re) = cache.get(pattern) {
        return Ok(re.clone());
    }
    let re = Regex::new(pattern).map_err(|e| format!("invalid pattern {pattern:?}: {e}"))?;
    cache.insert(pattern.to_string(), re.clone());
    Ok(re)
}

fn parse_state(name: &str) -> Result<AgentState, String> {
    serde_json::from_value(serde_json::Value::String(name.to_string())).map_err(|_| {
        format!("unknown state {name:?} (idle, working, blocked, waiting_subagents, error)")
    })
}

/// Helpers for writing harness handlers (launch phase). Not available to
/// standalone automation scripts, where they are meaningless.
pub fn harness_module() -> Module {
    let mut m = Module::new("harness");
    m.doc("Helpers for harness handler launch plans");
    m.doc_next("The `aciddog-run _hook <harness> <event>` command line for a hook entry");
    m.fn_("hook_command", |harness: &str, event: &str| {
        hook_command(harness, event)
    });
    m.doc_next("Prepend `injected` flags unless the user already passed an equivalent");
    m.fn_(
        "defaulted_args",
        |user: Vec<String>, injected: Vec<String>, equivalents: Vec<String>| -> Vec<String> {
            let injected: Vec<&str> = injected.iter().map(String::as_str).collect();
            let equivalents: Vec<&str> = equivalents.iter().map(String::as_str).collect();
            defaulted_args(&user, &injected, &equivalents)
        },
    );
    m.doc_next("Write an embedded extension asset into the cache; returns its path");
    m.fn_(
        "materialize_asset",
        |cache_dir: &str, name: &str| -> Result<String, String> {
            let contents = ASSETS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, c)| *c)
                .ok_or_else(|| format!("unknown embedded asset {name:?}"))?;
            materialize_asset(std::path::Path::new(cache_dir), name, contents)
                .map(|p| p.display().to_string())
                .map_err(|e| e.to_string())
        },
    );
    m.doc_next("Write private content-addressed text into the runner cache; returns its path");
    m.fn_(
        "materialize_text",
        |cache_dir: &str, label: &str, contents: &str| -> Result<String, String> {
            crate::system_prompt::materialize_text(std::path::Path::new(cache_dir), label, contents)
                .map(|path| path.display().to_string())
                .map_err(|error| error.to_string())
        },
    );
    m.doc_next("Encode a string as a TOML basic-string literal");
    m.fn_("toml_string", |value: &str| {
        crate::system_prompt::toml_string(value)
    });
    m.fn_("log", |msg: &str| tracing::info!(target: "script", "{msg}"));
    m.fn_(
        "warn",
        |msg: &str| tracing::warn!(target: "script", "{msg}"),
    );
    m
}

/// Read the live screen; wait for text to appear or disappear.
pub fn screen_module(host: &LateHost) -> Module {
    let mut m = Module::new("screen");
    m.doc("The live terminal screen: read rows, wait for text");

    let h = host.clone();
    m.doc_next("All visible screen rows, top to bottom");
    m.fn_("lines", move || -> Result<Vec<String>, String> {
        h.get()?.screen_rows()
    });

    let h = host.clone();
    m.doc_next("The bottom n rows (prompts, spinners and dialogs live there)");
    m.fn_("bottom", move |n: i64| -> Result<Vec<String>, String> {
        h.get()?.bottom_rows(n.clamp(0, u16::MAX as i64) as u16)
    });

    let h = host.clone();
    m.doc_next("Whether any visible row matches the regex");
    m.fn_("contains", move |pattern: &str| -> Result<bool, String> {
        let re = cached_regex(pattern)?;
        Ok(h.get()?.screen_rows()?.iter().any(|row| re.is_match(row)))
    });

    let h = host.clone();
    m.doc_next("Block until a visible row matches the regex; returns the row. Errors on timeout or session exit");
    m.fn_(
        "wait_for",
        move |pattern: &str, timeout_ms: i64| -> Result<String, String> {
            blocking_guard("screen::wait_for")?;
            let re = cached_regex(pattern)?;
            let host = h.get()?;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
            loop {
                if let Some(code) = host.exited() {
                    return Err(format!("session exited with code {code}"));
                }
                if let Some(row) = host.screen_rows()?.iter().find(|row| re.is_match(row)) {
                    return Ok(row.clone());
                }
                if Instant::now() >= deadline {
                    return Err(format!("timed out waiting for {pattern:?}"));
                }
                std::thread::sleep(POLL);
            }
        },
    );

    let h = host.clone();
    m.doc_next("Block until no visible row matches the regex. Errors on timeout or session exit");
    m.fn_(
        "wait_gone",
        move |pattern: &str, timeout_ms: i64| -> Result<(), String> {
            blocking_guard("screen::wait_gone")?;
            let re = cached_regex(pattern)?;
            let host = h.get()?;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
            loop {
                if let Some(code) = host.exited() {
                    return Err(format!("session exited with code {code}"));
                }
                if !host.screen_rows()?.iter().any(|row| re.is_match(row)) {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!("timed out waiting for {pattern:?} to clear"));
                }
                std::thread::sleep(POLL);
            }
        },
    );
    m
}

/// Send keypresses, text and pastes to the harness's PTY.
pub fn keys_module(host: &LateHost) -> Module {
    let mut m = Module::new("keys");
    m.doc("Send input to the harness (same key names as the keys.send RPC)");

    let h = host.clone();
    m.doc_next("Send a named key: \"Enter\", \"Escape\", \"C-c\", \"S-Tab\", \"Up\", ...");
    m.fn_("send", move |key: &str| -> Result<(), String> {
        h.get()?.send(&[KeyItem::Key(key.to_string())])
    });

    let h = host.clone();
    m.doc_next("Type text as-is");
    m.fn_("text", move |text: &str| -> Result<(), String> {
        h.get()?.send(&[KeyItem::Text(text.to_string())])
    });

    let h = host.clone();
    m.doc_next("Bracketed paste");
    m.fn_("paste", move |text: &str| -> Result<(), String> {
        h.get()?.send(&[KeyItem::Paste(text.to_string())])
    });
    m
}

/// Observe and report the agent state.
pub fn state_module(host: &LateHost) -> Module {
    let mut m = Module::new("state");
    m.doc("The agent state: idle, working, blocked, waiting_subagents, error");

    let h = host.clone();
    m.doc_next("The current state name");
    m.fn_("get", move || -> Result<String, String> {
        h.get()?.state()
    });

    let h = host.clone();
    m.doc_next("Block until the state matches. Errors on timeout or session exit");
    m.fn_(
        "wait",
        move |state: &str, timeout_ms: i64| -> Result<(), String> {
            blocking_guard("state::wait")?;
            let want = state_name(parse_state(state)?);
            let host = h.get()?;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
            loop {
                if host.state()? == want {
                    return Ok(());
                }
                if let Some(code) = host.exited() {
                    return Err(format!("session exited with code {code}"));
                }
                if Instant::now() >= deadline {
                    return Err(format!("timed out waiting for state {want:?}"));
                }
                std::thread::sleep(POLL);
            }
        },
    );

    let h = host.clone();
    m.doc_next("Report an authoritative state observation");
    m.fn_("report", move |state: &str| -> Result<(), String> {
        h.get()?.report(parse_state(state)?)
    });
    m
}

/// Regex over arbitrary text (screen functions take patterns directly).
pub fn re_module() -> Module {
    let mut m = Module::new("re");
    m.doc("Regular expressions (Rust regex syntax)");
    m.fn_(
        "is_match",
        |pattern: &str, text: &str| -> Result<bool, String> {
            Ok(cached_regex(pattern)?.is_match(text))
        },
    );
    m.doc_next("The first match, if any");
    m.fn_(
        "find",
        |pattern: &str, text: &str| -> Result<Option<String>, String> {
            Ok(cached_regex(pattern)?
                .find(text)
                .map(|m| m.as_str().to_string()))
        },
    );
    m.doc_next("Capture groups of the first match (index 0 = whole match, missing groups empty)");
    m.fn_(
        "captures",
        |pattern: &str, text: &str| -> Result<Option<Vec<String>>, String> {
            Ok(cached_regex(pattern)?.captures(text).map(|caps| {
                (0..caps.len())
                    .map(|i| {
                        caps.get(i)
                            .map(|m| m.as_str().to_string())
                            .unwrap_or_default()
                    })
                    .collect()
            }))
        },
    );
    m
}

pub fn time_module() -> Module {
    let mut m = Module::new("time");
    m.doc_next("Sleep (automation/script run only)");
    m.fn_("sleep_ms", |ms: i64| -> Result<(), String> {
        blocking_guard("time::sleep_ms")?;
        std::thread::sleep(Duration::from_millis(ms.max(0) as u64));
        Ok(())
    });
    m.doc_next("Milliseconds since the Unix epoch");
    m.fn_("now_ms", || -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    });
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_cache_compiles_once_and_rejects_bad_patterns() {
        let a = cached_regex(r"^\s*>\s*$").unwrap();
        let b = cached_regex(r"^\s*>\s*$").unwrap();
        assert_eq!(a.as_str(), b.as_str());
        assert!(cached_regex(r"(unclosed").is_err());
    }

    #[test]
    fn blocking_guard_blocks_by_default() {
        std::thread::spawn(|| {
            assert!(blocking_guard("test").is_err());
            allow_blocking();
            assert!(blocking_guard("test").is_ok());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn state_names_round_trip() {
        for name in ["idle", "working", "blocked", "waiting_subagents", "error"] {
            assert_eq!(state_name(parse_state(name).unwrap()), name);
        }
        assert!(parse_state("bogus").is_err());
    }
}
