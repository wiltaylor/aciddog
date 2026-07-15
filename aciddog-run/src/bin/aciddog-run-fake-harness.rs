//! Scriptable stand-in harness for e2e tests. Reads commands from stdin
//! (i.e. through the PTY, so tests can drive it with keys.send):
//!
//!   say <text>     print a line of plain output
//!   spin           show a spinner row (busy heuristic)
//!   dialog         show a permission dialog (blocked heuristic)
//!   prompt         show an idle prompt (idle heuristic)
//!   /model         show a model picker (like the real harnesses)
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
