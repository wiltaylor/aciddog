use regex::Regex;

use super::AgentState;
use crate::config::HarnessOverrides;

/// Screen-content classification rules for one harness. Matched against the
/// bottom rows of the live screen, where prompts, spinners and dialogs live.
pub struct RuleSet {
    pub blocked: Vec<Regex>,
    pub busy: Vec<Regex>,
    pub idle: Vec<Regex>,
    /// Rows from the bottom of the screen to scan.
    pub scan_rows: u16,
    /// Output quiescence before a stale `working` degrades to `idle`.
    pub idle_after_ms: u64,
    /// How long after output activity to wait before scanning (coalesces
    /// redraw storms).
    pub debounce_ms: u64,
}

impl RuleSet {
    /// Classify the visible tail of the screen. Blocked wins over busy wins
    /// over idle: a permission dialog usually coexists with a spinner row.
    pub fn classify(&self, rows: &[String]) -> Option<AgentState> {
        let matches = |pats: &[Regex]| rows.iter().any(|r| pats.iter().any(|p| p.is_match(r)));
        if matches(&self.blocked) {
            Some(AgentState::Blocked)
        } else if matches(&self.busy) {
            Some(AgentState::Working)
        } else if matches(&self.idle) {
            Some(AgentState::Idle)
        } else {
            None
        }
    }
}

fn rx(pats: &[&str]) -> Vec<Regex> {
    pats.iter().map(|p| Regex::new(p).expect("invalid built-in pattern")).collect()
}

/// Built-in per-harness rules, extended by config overrides. Patterns were
/// seeded from the TUIs as shipped in mid-2026; the config file can append
/// to them without a rebuild.
pub fn ruleset_for(harness: &str, overrides: Option<&HarnessOverrides>) -> RuleSet {
    let (blocked, busy, idle): (Vec<&str>, Vec<&str>, Vec<&str>) = match harness {
        "claude" => (
            vec![
                r"Do you want",
                r"Would you like",
                r"❯\s+1\.",
                r"Allow .*\?",
                r"\(esc to close\)",
                r"Waiting for your input",
            ],
            vec![r"esc to interrupt", r"ctrl\+c to stop"],
            vec![r"^\s*>\s*$", r"\? for shortcuts", r"bypass permissions"],
        ),
        "codex" => (
            vec![r"Allow command\?", r"Yes.*No", r"press enter to approve", r"❯\s+1\."],
            vec![r"[Ee]sc to interrupt", r"[Ww]orking"],
            vec![r"⏎ send", r"^\s*›\s*$"],
        ),
        "copilot" => (
            vec![r"Do you want", r"Allow .*\?", r"❯\s+1\.", r"\(y\)es"],
            vec![r"[Ee]sc to cancel", r"Working on it"],
            vec![r"^\s*>\s*$", r"how can I help"],
        ),
        "opencode" => (
            vec![r"[Pp]ermission", r"❯\s+1\.", r"Yes.*No"],
            vec![r"esc.*interrupt", r"working"],
            vec![r"^\s*>\s*$"],
        ),
        "pi" | "omp" => (
            vec![r"❯\s+1\.", r"Yes.*No", r"[Aa]llow"],
            vec![r"esc.*interrupt"],
            vec![r"^\s*›\s*$", r"^\s*>\s*$"],
        ),
        _ => (
            vec![r"Do you want", r"\[y/N\]", r"\(y/n\)", r"❯\s+1\."],
            vec![r"esc to interrupt"],
            vec![r"[$❯>›]\s*$"],
        ),
    };

    let mut set = RuleSet {
        blocked: rx(&blocked),
        busy: rx(&busy),
        idle: rx(&idle),
        scan_rows: 12,
        idle_after_ms: 30_000,
        debounce_ms: 400,
    };

    // Spinner glyphs shared by all of these TUIs (braille class + a few
    // others) — a spinner at the start of a bottom row means busy.
    const SPINNER: &str = "[⠁⠂⠄⡀⢀⠠⠐⠈⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏◐◓◑◒✢✳✶✻✽]";
    set.busy.push(Regex::new(&format!(r"^\s*{SPINNER}\s*\S")).unwrap());

    if let Some(o) = overrides {
        if let Some(ms) = o.idle_after_ms {
            set.idle_after_ms = ms;
        }
        if let Some(ms) = o.debounce_ms {
            set.debounce_ms = ms;
        }
        let append = |dst: &mut Vec<Regex>, pats: &[String]| {
            for p in pats {
                match Regex::new(p) {
                    Ok(r) => dst.push(r),
                    Err(e) => tracing::warn!("ignoring invalid pattern {p:?}: {e}"),
                }
            }
        };
        append(&mut set.blocked, &o.blocked_patterns);
        append(&mut set.busy, &o.busy_patterns);
        append(&mut set.idle, &o.idle_patterns);
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn blocked_beats_busy() {
        let set = ruleset_for("claude", None);
        let screen = rows(&["✻ Thinking…", "Do you want to proceed?", "❯ 1. Yes"]);
        assert_eq!(set.classify(&screen), Some(AgentState::Blocked));
    }

    #[test]
    fn spinner_is_busy() {
        let set = ruleset_for("claude", None);
        assert_eq!(
            set.classify(&rows(&["⠹ Reticulating splines… (esc to interrupt)"])),
            Some(AgentState::Working)
        );
    }

    #[test]
    fn bare_prompt_is_idle() {
        let set = ruleset_for("claude", None);
        assert_eq!(set.classify(&rows(&["", " > ", "? for shortcuts"])), Some(AgentState::Idle));
    }

    #[test]
    fn nothing_matches_is_none() {
        let set = ruleset_for("claude", None);
        assert_eq!(set.classify(&rows(&["just some log output"])), None);
    }

    #[test]
    fn config_patterns_extend() {
        let overrides = HarnessOverrides {
            blocked_patterns: vec!["CUSTOM DIALOG".into()],
            ..Default::default()
        };
        let set = ruleset_for("claude", Some(&overrides));
        assert_eq!(set.classify(&rows(&["CUSTOM DIALOG"])), Some(AgentState::Blocked));
    }
}
