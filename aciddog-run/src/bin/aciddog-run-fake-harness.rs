//! Scriptable stand-in harness for e2e tests. Reads commands from stdin
//! (i.e. through the PTY, so tests can drive it with keys.send):
//!
//!   say <text>     print a line of plain output
//!   spin           show a spinner row (busy heuristic)
//!   dialog         show a permission dialog (blocked heuristic)
//!   prompt         show an idle prompt (idle heuristic)
//!   /model         show a model picker (like the real harnesses)
//!   trustgate      re-enact claude's first-run folder-trust gate: show it
//!                  unless this cwd is trusted in the claude state file
//!   codextrustgate the same for codex's gate, which is keyed by exact path
//!                  (cwd or its git root) in $CODEX_HOME/config.toml
//!   report <state> send an authoritative state.report to $ACIDDOG_RUN_SOCKET
//!   sleep <ms>     pause processing
//!   exit <code>    exit with the given code
//!
//! Each display command clears the screen and draws at the bottom, like a
//! real TUI. `FAKE_SCRIPT` may contain ;-separated commands run at startup.

use std::io::{BufRead, Write};

fn display(content: &str) {
    // Clear, jump to the last row (clamped), draw upward from there.
    let lines: Vec<&str> = content.lines().collect();
    print!("\x1b[2J\x1b[999;1H");
    for (i, line) in lines.iter().enumerate() {
        // Move up to make room, then print each line.
        if i == 0 && lines.len() > 1 {
            print!("\x1b[{}A", lines.len() - 1);
        }
        print!("{line}");
        if i + 1 < lines.len() {
            print!("\x1b[1B\x1b[999D");
        }
    }
    let _ = std::io::stdout().flush();
}

fn report(state: &str) {
    let Ok(socket) = std::env::var("ACIDDOG_RUN_SOCKET") else {
        return;
    };
    let request = format!(
        "{}\n",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": null,
            "method": "state.report",
            "params": {"source": "fake", "state": state},
        })
    );
    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket) {
        let _ = stream.write_all(request.as_bytes());
    }
}

/// Whether claude would consider the current directory trusted: its state
/// file (`$CLAUDE_CONFIG_DIR/.claude.json`, else `$HOME/.claude.json`) carries
/// `projects["<dir>"].hasTrustDialogAccepted = true` for the cwd or any
/// ancestor of it — trust is inherited downwards.
fn cwd_is_trusted() -> bool {
    let state_path = match std::env::var("CLAUDE_CONFIG_DIR") {
        Ok(dir) if !dir.is_empty() => std::path::PathBuf::from(dir).join(".claude.json"),
        _ => match std::env::var("HOME") {
            Ok(home) => std::path::PathBuf::from(home).join(".claude.json"),
            Err(_) => return false,
        },
    };
    let Ok(bytes) = std::fs::read(&state_path) else {
        return false;
    };
    let Ok(state) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    cwd.ancestors().any(|dir| {
        dir.to_str().is_some_and(|key| {
            state["projects"][key]["hasTrustDialogAccepted"] == serde_json::Value::Bool(true)
        })
    })
}

/// Whether codex would consider the current directory trusted: its config
/// (`$CODEX_HOME/config.toml`, else `$HOME/.codex/config.toml`) carries
/// `[projects."<dir>"] trust_level = "trusted"` for the cwd or for the git
/// repository root containing it.
///
/// Deliberately **not** an ancestor walk. Codex inherits trust from neither an
/// arbitrary ancestor nor a mid-level non-git directory (measured — see
/// `runner/trust.rs`), so anything laxer here would let a seeder that trusts
/// the workspace root pass a test the real codex would gate on.
fn codex_cwd_is_trusted() -> bool {
    let config_path = match std::env::var("CODEX_HOME") {
        Ok(dir) if !dir.is_empty() => std::path::PathBuf::from(dir).join("config.toml"),
        _ => match std::env::var("HOME") {
            Ok(home) => std::path::PathBuf::from(home).join(".codex/config.toml"),
            Err(_) => return false,
        },
    };
    let Ok(text) = std::fs::read_to_string(&config_path) else {
        return false;
    };
    let Ok(config) = aciddog_merge::parse_to_value(aciddog_merge::Fmt::Toml, &text) else {
        return false;
    };
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    let git_root = cwd
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(std::path::Path::to_path_buf);
    [Some(cwd), git_root]
        .into_iter()
        .flatten()
        .any(|dir| match dir.to_str() {
            Some(key) => {
                config["projects"][key]["trust_level"]
                    == serde_json::Value::String("trusted".to_string())
            }
            None => false,
        })
}

fn run_command(cmd: &str) {
    let cmd = cmd.trim();
    let (verb, rest) = cmd.split_once(' ').unwrap_or((cmd, ""));
    match verb {
        "say" => display(rest),
        "spin" => display("⠹ Reticulating splines… (esc to interrupt)"),
        "dialog" => display("Do you want to proceed?\n❯ 1. Yes\n  2. No"),
        "prompt" => display("❯ "),
        // A /model picker like the real harnesses pop; any keys sent after
        // it (Down, Escape) just buffer on stdin until the next newline.
        "/model" => display("Select model\n❯ 1. alpha\n  2. beta\n  3. gamma\n(esc to close)"),
        // Claude Code 2.1.x's wording, verbatim enough for a screen assert.
        // An untrusted cwd wedges here forever: nothing in a headless session
        // answers the selector.
        "trustgate" => {
            if cwd_is_trusted() {
                display("TRUST OK\n❯ ");
            } else {
                display(
                    "Quick safety check: Is this a project you created or one you trust?\n\
                     ❯ 1. Yes, I trust this folder\n  2. No, exit",
                );
            }
        }
        // Codex 0.146.0's wording, verbatim from a PTY probe of the real
        // thing, down to the `›` selector marker (codex draws that, not `❯`).
        "codextrustgate" => {
            if codex_cwd_is_trusted() {
                display("TRUST OK\n› ");
            } else {
                display(
                    "You are in a directory that has not been trusted\n\
                     Do you trust the contents of this directory?\n\
                     › 1. Yes, continue\n  2. No, quit\n\
                     Press enter to continue",
                );
            }
        }
        "report" => report(rest),
        "sleep" => {
            let ms: u64 = rest.parse().unwrap_or(100);
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        "exit" => std::process::exit(rest.parse().unwrap_or(0)),
        "" => {}
        // Echo the whole line so tests can assert on injected prompt content.
        _ => display(&format!("fake-harness: unknown command {cmd}")),
    }
}

fn main() {
    // Echo argv in the banner so e2e tests can assert what the handler's
    // prepare_launch produced (newlines flattened — the screen is line-based).
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        display("FAKE HARNESS READY\n❯ ");
    } else {
        let joined = args.join(" | ").replace('\n', "\\n");
        display(&format!("FAKE HARNESS READY\nARGS: {joined}\n❯ "));
    }

    if let Ok(script) = std::env::var("FAKE_SCRIPT") {
        for cmd in script.split(';') {
            run_command(cmd);
        }
    }

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        run_command(&line);
    }
}
