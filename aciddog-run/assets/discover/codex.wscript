// Scrape codex's /model picker. Layout pinned against codex 0.144.x
// (mid-2026):
//
//   Select Model and Effort
// › 1. gpt-5.6-sol (current)  Latest frontier agentic coding model.
//   2. gpt-5.6-terra          Balanced agentic coding model for everyday work.
//
// Rows carry literal model ids. Note: codex's trust dialog is NOT reliably
// classified as blocked (heuristics-only when hooks aren't integrated), so
// readiness checks the screen, never just the state.

use screen
use keys
use state
use time
use re

// The last few non-empty rows — a fresh TUI draws top-aligned, so the
// literal bottom of the grid is often blank.
fn tail() -> string {
    let rows = []
    match screen::lines() {
        Ok(all) => {
            for r in all {
                if r.trim() != "" {
                    rows.push(r.trim())
                }
            }
        }
        Err(_) => {}
    }
    let out = ""
    let i = rows.len() - 6
    if i < 0 {
        i = 0
    }
    while i < rows.len() {
        match rows.get(i) {
            Some(r) => out = out + " | " + r
            None => {}
        }
        i = i + 1
    }
    out
}

fn wait_ready() -> Result[unit, string] {
    let deadline = time::now_ms() + 60000
    while time::now_ms() < deadline {
        // First-run directory-trust dialog: safe to accept for a throwaway
        // session in $HOME.
        if screen::contains("Do you trust the contents of this directory")? {
            keys::send("Enter")?
            time::sleep_ms(800)
            continue
        }
        // Composer visible = ready (state may still read "working"). The
        // composer is `› <placeholder or typed text>`; a numbered `› 1.`
        // row is a dialog selector, not the composer.
        let idle = state::get()? == "idle"
        let composer = screen::contains("^\\s*›\\s+[^\\d\\s]")?
        let send_hint = screen::contains("⏎ send")?
        if idle || composer || send_hint {
            return Ok(())
        }
        if state::get()? == "error" {
            return Err("codex errored during startup:" + tail())
        }
        time::sleep_ms(250)
    }
    Err("timed out waiting for the codex composer (is codex logged in?):" + tail())
}

fn open_picker() -> Result[unit, string] {
    let attempt = 0
    while attempt < 2 {
        keys::text("/model")?
        time::sleep_ms(500)
        keys::send("Enter")?
        match screen::wait_for("Select Model and Effort", 15000) {
            Ok(_) => return Ok(())
            Err(_) => {
                keys::send("Escape")?
                time::sleep_ms(400)
                attempt = attempt + 1
            }
        }
    }
    Err("the /model picker never appeared:" + tail())
}

fn discover() -> Result[List[string], string] {
    wait_ready()?
    open_picker()?
    let out = []
    let stale = 0
    while stale < 3 {
        let before = out.len()
        for row in screen::lines()? {
            // Literal ids; the "(current)" marker and description sit after
            // the captured token. Effort variants dedupe away.
            match re::captures("^\\s*›?\\s*\\d+\\.\\s+([A-Za-z0-9][A-Za-z0-9._-]*)", row)? {
                Some(caps) => {
                    match caps.get(1) {
                        Some(name) => {
                            let id = name.to_lower()
                            if id != "" && !out.contains(id) {
                                out.push(id)
                            }
                        }
                        None => {}
                    }
                }
                None => {}
            }
        }
        if out.len() == before {
            stale = stale + 1
        } else {
            stale = 0
        }
        keys::send("Down")?
        time::sleep_ms(120)
    }
    keys::send("Escape")?
    match screen::wait_gone("Select Model and Effort", 5000) {
        Ok(_) => {}
        Err(_) => {}
    }
    if out.len() == 0 {
        return Err("no picker rows matched — has the /model layout changed?" + tail())
    }
    Ok(out)
}
