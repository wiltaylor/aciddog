use regex::Regex;

use super::AgentState;
use crate::config::HarnessOverrides;

/// Screen-content classification rules for one harness. Matched against the
/// bottom rows of the live screen, where prompts, spinners and dialogs live.
pub struct RuleSet {
    /// Occurrence-triggered errors matched against newly emitted PTY text.
    pub output_errors: Vec<Regex>,
    /// Occurrence-triggered provider auth failures; these latch the session.
    pub auth_errors: Vec<Regex>,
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
    pats.iter()
        .map(|p| Regex::new(p).expect("invalid built-in pattern"))
        .collect()
}

/// Provider-session failure conditions shared by every harness. On their own
/// these are *not* latch-worthy — any subprocess can print them — so they only
/// ever appear paired with [`AUTH_DIRECTIVE`].
const AUTH_CONDITION: &str = r"(?:login\s+expired|invalid\s+api[_\s-]?key|oauth\s+token\s+(?:has\s+)?expired|credit\s+balance\s+is\s+too\s+low)";

/// The actionable half of a harness auth banner: an instruction to log in
/// again. Tool output that merely reports someone else's 401 does not carry
/// one of these.
const AUTH_DIRECTIVE: &str =
    r"(?:/login\b|please\s+run\b|log\s+in\s+again|sign\s+in\s+again|re-?authenticate)";

/// Characters allowed between the two halves. The detector normalises the PTY
/// stream to spaced ASCII, so this is a plain character run; keep it short
/// enough that the halves must belong to the same message.
const AUTH_GAP: usize = 60;

/// Shared finishing pass: the spinner pattern all these TUIs use, then
/// config-file overrides on top.
fn finish(mut set: RuleSet, overrides: Option<&HarnessOverrides>) -> RuleSet {
    // Spinner glyphs shared by all of these TUIs (braille class + a few
    // others) — a spinner at the start of a bottom row means busy.
    const SPINNER: &str = "[⠁⠂⠄⡀⢀⠠⠐⠈⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏◐◓◑◒✢✳✶✻✽]";
    set.busy
        .push(Regex::new(&format!(r"^\s*{SPINNER}\s*\S")).unwrap());
    // Provider auth failures every harness can hit, on top of whatever its
    // own handler declares.
    //
    // The governing rule: a pattern may only latch if it matches text a
    // *harness* emits about *its own* provider session. These are matched
    // against the raw output stream, which carries the agent's own prose and
    // the stdout of every command it runs — not just harness chrome — and a
    // match latches the session until a human clears it. A condition on its
    // own ("401 Unauthorized", "authentication failed") is something any
    // subprocess can print: git, curl, psql, a test fixture, `aciddog status`
    // against an auth-enabled bridge, or the agent simply discussing a login
    // error. So each condition below must co-occur with an actionable login
    // directive, close enough that the two halves are necessarily the same
    // message.
    //
    // Either order: harnesses print "Login expired · Please run /login" as
    // often as "Please run /login — your OAuth token has expired".
    let condition_first = format!("(?i){AUTH_CONDITION}.{{0,{AUTH_GAP}}}{AUTH_DIRECTIVE}");
    let directive_first = format!("(?i){AUTH_DIRECTIVE}.{{0,{AUTH_GAP}}}{AUTH_CONDITION}");
    set.auth_errors.extend(rx(&[
        r"(?i)please\s+run\s+/login",
        condition_first.as_str(),
        directive_first.as_str(),
    ]));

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

/// Compile the declarative rules a handler script exported. Zero timings
/// mean "use the default"; invalid patterns are skipped with a warning,
/// like config overrides.
pub fn ruleset_from(
    rules: &crate::runner::script::types::Rules,
    overrides: Option<&HarnessOverrides>,
) -> RuleSet {
    let compile = |pats: &[String]| -> Vec<Regex> {
        pats.iter()
            .filter_map(|p| match crate::runner::script::modules::cached_regex(p) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!("ignoring invalid handler pattern: {e}");
                    None
                }
            })
            .collect()
    };
    let set = RuleSet {
        output_errors: compile(&rules.errors),
        auth_errors: compile(&rules.auth),
        blocked: compile(&rules.blocked),
        busy: compile(&rules.busy),
        idle: compile(&rules.idle),
        scan_rows: if rules.scan_rows > 0 {
            rules.scan_rows.min(u16::MAX as i64) as u16
        } else {
            12
        },
        idle_after_ms: if rules.idle_after_ms > 0 {
            rules.idle_after_ms as u64
        } else {
            30_000
        },
        debounce_ms: if rules.debounce_ms > 0 {
            rules.debounce_ms as u64
        } else {
            400
        },
    };
    finish(set, overrides)
}

/// Generic rules for harnesses without a handler script.
pub fn fallback(overrides: Option<&HarnessOverrides>) -> RuleSet {
    let set = RuleSet {
        output_errors: vec![],
        auth_errors: vec![],
        blocked: rx(&[r"Do you want", r"\[y/N\]", r"\(y/n\)", r"❯\s+1\."]),
        busy: rx(&[r"esc to interrupt"]),
        idle: rx(&[r"[$❯>›]\s*$"]),
        scan_rows: 12,
        idle_after_ms: 30_000,
        debounce_ms: 400,
    };
    finish(set, overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::script::types::Rules;

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn blocked_beats_busy() {
        let set = fallback(None);
        let screen = rows(&["esc to interrupt", "Do you want to proceed?", "❯ 1. Yes"]);
        assert_eq!(set.classify(&screen), Some(AgentState::Blocked));
    }

    #[test]
    fn spinner_is_busy() {
        let set = fallback(None);
        assert_eq!(
            set.classify(&rows(&["⠹ Reticulating splines…"])),
            Some(AgentState::Working)
        );
    }

    #[test]
    fn nothing_matches_is_none() {
        let set = fallback(None);
        assert_eq!(set.classify(&rows(&["just some log output"])), None);
    }

    #[test]
    fn script_rules_compile_with_defaults() {
        let rules = Rules {
            blocked: vec!["BLOCKED".into()],
            busy: vec!["(broken".into()], // skipped with a warning
            idle: vec![r"^\s*>\s*$".into()],
            ..Default::default()
        };
        let set = ruleset_from(&rules, None);
        assert_eq!(set.scan_rows, 12);
        assert_eq!(set.idle_after_ms, 30_000);
        assert_eq!(set.debounce_ms, 400);
        assert_eq!(set.classify(&rows(&["BLOCKED"])), Some(AgentState::Blocked));
        assert_eq!(set.classify(&rows(&[" > "])), Some(AgentState::Idle));
        // The shared spinner pattern still applies to script rules.
        assert_eq!(
            set.classify(&rows(&["⠹ working…"])),
            Some(AgentState::Working)
        );
    }

    #[test]
    fn config_patterns_extend() {
        let overrides = HarnessOverrides {
            blocked_patterns: vec!["CUSTOM DIALOG".into()],
            ..Default::default()
        };
        let set = ruleset_from(&Rules::default(), Some(&overrides));
        assert_eq!(
            set.classify(&rows(&["CUSTOM DIALOG"])),
            Some(AgentState::Blocked)
        );
    }
}
