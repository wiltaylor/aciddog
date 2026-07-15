// Scrape copilot's /model picker. Layout pinned against copilot 1.0.70
// (mid-2026):
//
//    Model                     Cost   Reasoning
//  ❯ Auto                      —      —
//    GPT-5.4                   6x     Medium
//    Claude Haiku 4.5 ✓        0.33x  —
//    Gemini 3.1 Pro (Preview)  6x     Medium
//   ❯  Search models…
//
// No title row — the column header is the "picker is open" anchor. No row
// numbers; every real model row carries a premium multiplier (`Nx`) in the
// Cost column, which is the scrape anchor — "Auto" (a mode, not a model:
// cost `—`) and the search/hint chrome carry no multiplier and fall out
// naturally. Display names normalize to the CLI's kebab-case ids
// (claude-haiku-4.5, gpt-5.4).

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
        // First-run folder-trust dialog: safe to accept for a throwaway
        // session in $HOME ("Yes" is the highlighted default).
        if screen::contains("Do you trust the files in this folder")? {
            keys::send("Enter")?
            time::sleep_ms(800)
            continue
        }
        let idle = state::get()? == "idle"
        let greeting = screen::contains("(?i)how can I help")?
        let prompt = screen::contains("^\\s*>\\s*$")?
        // The composer's hint row — copilot's box-drawn composer has no
        // `>` prompt.
        let hint = screen::contains("commands · \\? help")?
        if idle || greeting || prompt || hint {
            return Ok(())
        }
        if state::get()? == "error" {
            return Err("copilot errored during startup:" + tail())
        }
        time::sleep_ms(250)
    }
    Err("timed out waiting for the copilot prompt (is copilot logged in?):" + tail())
}

fn open_picker() -> Result[unit, string] {
    let attempt = 0
    while attempt < 2 {
        keys::text("/model")?
        time::sleep_ms(500)
        keys::send("Enter")?
        match screen::wait_for("Model\\s+Cost\\s+Reasoning", 15000) {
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

// "Claude Haiku 4.5 ✓" / "GPT-5 mini (default)" / "Gemini 3.1 Pro (Preview)"
// → claude-haiku-4.5 / gpt-5-mini / gemini-3.1-pro.
fn normalize(name: string) -> string {
    let base = name
    match name.split("(").get(0) {
        Some(head) => base = head
        None => {}
    }
    let cleaned = base.replace("✓", "").replace("✔", "").trim()
    cleaned.to_lower().replace(" ", "-")
}

fn discover() -> Result[List[string], string] {
    wait_ready()?
    open_picker()?
    let out = []
    let stale = 0
    while stale < 3 {
        let before = out.len()
        for row in screen::lines()? {
            // Name up to the Nx cost column; the Reasoning column and the
            // right border follow, so no end anchor.
            match re::captures("^\\s*❯?\\s*([A-Za-z][A-Za-z0-9 ().✓✔/_-]*?)\\s+[0-9.]+x(\\s|$)", row)? {
                Some(caps) => {
                    match caps.get(1) {
                        Some(name) => {
                            let id = normalize(name)
                            if id != "" && id != "auto" && !out.contains(id) {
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
    match screen::wait_gone("Search models", 5000) {
        Ok(_) => {}
        Err(_) => {}
    }
    if out.len() == 0 {
        return Err("no picker rows matched — has the /model layout changed?" + tail())
    }
    Ok(out)
}
