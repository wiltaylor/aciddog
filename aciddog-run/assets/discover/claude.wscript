// Scrape claude's /model picker. Layout pinned against claude 2.1.x
// (mid-2026):
//
//   Select model
//     1. Default (recommended)  Opus 4.8 with 1M context · Best for …
//   ❯ 3. Fable ✔                Fable 5 · Most capable for …
//
// Rows are `N. <DisplayName>`; the display name's first token lowercased is
// the CLI alias (fable/opus/sonnet/haiku). "Default" is a preference, not a
// model — skipped.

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

// Reach the composer, answering only KNOWN first-run dialogs — the session
// is a throwaway in $HOME, so accepting folder trust / the bypass-permissions
// confirmation is safe. Anything else blocking is an error.
fn wait_ready() -> Result[unit, string] {
    let deadline = time::now_ms() + 60000
    while time::now_ms() < deadline {
        let trust = screen::contains("Is this a project you created")?
        let bypass = screen::contains("(?i)bypass permissions mode")?
        if trust || bypass {
            keys::send("Enter")?
            time::sleep_ms(800)
            continue
        }
        let s = state::get()?
        if s == "idle" {
            return Ok(())
        }
        if s == "error" {
            return Err("claude errored during startup:" + tail())
        }
        time::sleep_ms(250)
    }
    Err("timed out waiting for the claude prompt (is claude logged in?):" + tail())
}

// Type /model and Enter (the slash popup highlights the exact match); one
// Escape-and-retype retry covers a popup misfire.
fn open_picker() -> Result[unit, string] {
    let attempt = 0
    while attempt < 2 {
        keys::text("/model")?
        time::sleep_ms(500)
        keys::send("Enter")?
        match screen::wait_for("Select model", 15000) {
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

fn normalize(name: string) -> string {
    if name == "Default" {
        return ""
    }
    name.to_lower()
}

fn discover() -> Result[List[string], string] {
    wait_ready()?
    open_picker()?
    // Page with Down and re-scrape until 3 passes add nothing — the 24-row
    // detached viewport may not show every row at once, and the picker is
    // alt-screen (nothing scrolls into history).
    let out = []
    let stale = 0
    while stale < 3 {
        let before = out.len()
        for row in screen::lines()? {
            match re::captures("^\\s*❯?\\s*\\d+\\.\\s+(\\S+)", row)? {
                Some(caps) => {
                    match caps.get(1) {
                        Some(name) => {
                            let id = normalize(name)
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
    match screen::wait_gone("Select model", 5000) {
        Ok(_) => {}
        Err(_) => {}
    }
    if out.len() == 0 {
        return Err("no picker rows matched — has the /model layout changed?" + tail())
    }
    Ok(out)
}
