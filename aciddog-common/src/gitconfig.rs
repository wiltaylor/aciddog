//! Guard for git's `GIT_CONFIG_*` env protocol (git ≥ 2.31):
//! `GIT_CONFIG_COUNT` plus a *contiguous* run of `GIT_CONFIG_KEY_n` /
//! `GIT_CONFIG_VALUE_n` pairs, `n` in `0..COUNT`.
//!
//! Every spawner in the tree injects such a set (the workspace's per-URL git
//! credentials), and the count and its pairs are one atomic unit: git refuses
//! **every** invocation — before doing any work — if `COUNT` names a pair that
//! is not there:
//!
//! ```text
//! error: missing config key GIT_CONFIG_KEY_1
//! fatal: unable to parse command-line config
//! ```
//!
//! Measured on git 2.54.0, and the asymmetry is the whole design (t-51e53d5a3f64):
//!
//! | effective env | git |
//! | --- | --- |
//! | `COUNT=2`, only index 0 present | fatal |
//! | `COUNT=2`, `KEY_1` present, `VALUE_1` absent | fatal |
//! | `COUNT=2`, no pairs at all | fatal |
//! | `COUNT=abc` | fatal (bogus count) |
//! | `COUNT=1` with a stale index 1 still present | fine, tail ignored |
//! | no `GIT_CONFIG_*` at all | fine, ambient auth |
//!
//! An **over**-count is fatal; an **under**-count is harmless. So clamping
//! `COUNT` down to the largest contiguous prefix is never worse than what the
//! child would otherwise have got, and — unlike dropping the set wholesale —
//! it keeps whatever entries are genuinely there.
//!
//! Be precise about what that last part buys, because the builder's own shape
//! makes it less than it sounds: for one credentialed https repo index 0 is
//! the helper **reset** (`credential.<url>.helper` = empty, so an ambient
//! helper cannot shadow the assigned one) and index 1 is the helper itself. So
//! the reported `COUNT=2`-with-only-index-0 case clamps to a set that
//! *disables* helpers for that URL rather than one that authenticates it: git
//! works again — which is the point, and is strictly better than no git at all
//! — but that repo gets neither its assigned credential nor ambient fallback
//! until the next spawn rebuilds the env. A truncated set is still strictly
//! worse than no set: with no set the child falls back to ambient auth and git
//! works *and* authenticates.
//!
//! The set a child actually reads is (inherited ∪ applied), so the guard runs
//! over the **effective** env at the last hop before spawn, never over the
//! vector a builder returned in isolation.

use std::collections::BTreeMap;

/// The count variable. The pairs it governs are `GIT_CONFIG_KEY_n` /
/// `GIT_CONFIG_VALUE_n`.
pub const COUNT: &str = "GIT_CONFIG_COUNT";

const KEY_PREFIX: &str = "GIT_CONFIG_KEY_";
const VALUE_PREFIX: &str = "GIT_CONFIG_VALUE_";

/// `GIT_CONFIG_KEY_{i}`.
pub fn key_var(i: usize) -> String {
    format!("{KEY_PREFIX}{i}")
}

/// `GIT_CONFIG_VALUE_{i}`.
pub fn value_var(i: usize) -> String {
    format!("{VALUE_PREFIX}{i}")
}

/// True for the three variables that make up the count/pair protocol.
///
/// Deliberately *not* every `GIT_CONFIG_*` name: `GIT_CONFIG_GLOBAL`,
/// `GIT_CONFIG_SYSTEM` and `GIT_CONFIG_NOSYSTEM` point at config *files*,
/// take no part in the count, and are none of this guard's business — wiping
/// them would change behaviour the truncation never touched.
pub fn is_protocol_var(key: &str) -> bool {
    if key == COUNT {
        return true;
    }
    for prefix in [KEY_PREFIX, VALUE_PREFIX] {
        if let Some(index) = key.strip_prefix(prefix) {
            return !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit());
        }
    }
    false
}

/// The protocol variables out of an environment, as a map. Takes anything
/// that yields `(key, value)` — `std::env::vars()`, a `CommandBuilder`'s full
/// env, a test fixture.
pub fn protocol_vars<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    vars.into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .filter(|(k, _)| is_protocol_var(k))
        .collect()
}

/// What a spawner must do to a child's env to make its `GIT_CONFIG_*` set
/// parseable. Produced by [`inspect`]; the caller applies `set` with its
/// command type's `env` and `remove` with its `env_remove`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repair {
    /// `GIT_CONFIG_COUNT` exactly as the child would have seen it.
    pub declared: String,
    /// Pairs actually present as a contiguous prefix — the repaired count.
    pub kept: usize,
    /// Variables to set on the child.
    pub set: Vec<(String, String)>,
    /// Variables to remove from the child.
    pub remove: Vec<String>,
    /// Config key *names* of the kept prefix (`credential.<url>.helper`, …).
    /// Names only: a `GIT_CONFIG_VALUE_n` for a credential helper expands the
    /// secret vars, so no value ever reaches a log line.
    pub keys: Vec<String>,
}

impl Repair {
    /// One `warn` naming what was repaired. Values never appear.
    pub fn log(&self, child: &str) {
        tracing::warn!(
            child = %child,
            declared = %self.declared,
            repaired = self.kept,
            keys = %self.keys.join(","),
            removed = %self.remove.join(","),
            "repaired a malformed GIT_CONFIG_* set before spawn: the declared count exceeds the contiguous KEY/VALUE pairs present, which makes git refuse every command in the child"
        );
    }
}

/// Inspect a child's **effective** `GIT_CONFIG_*` set (inherited overlaid with
/// whatever the spawner applies) and return the repair it needs, or `None`
/// when git will accept it as it stands.
///
/// - No `GIT_CONFIG_COUNT` at all → `None`. Stray `KEY_n`/`VALUE_n` without a
///   count are inert; git never looks at them.
/// - A non-numeric count (including the empty string) counts as zero pairs.
/// - `kept` = the largest `n ≤ declared` for which `KEY_0..KEY_{n-1}` **and**
///   `VALUE_0..VALUE_{n-1}` are all present.
/// - `kept == declared` and the count written canonically → `None`. A
///   well-formed set is passed through byte-for-byte, and an inherited tail
///   past the count is left alone: git already ignores it, and clamping is no
///   licence to rewrite a valid set.
/// - `0 < kept < declared` → clamp `COUNT` down to `kept`; the pairs
///   themselves are untouched (the leftover tail is now the harmless kind).
/// - `kept == 0` → remove *every* protocol variable, so no stray count is
///   left behind and the child falls back to ambient auth.
pub fn inspect(effective: &BTreeMap<String, String>) -> Option<Repair> {
    let declared_raw = effective.get(COUNT)?;
    let declared = declared_raw.trim().parse::<usize>().ok();
    let declared_n = declared.unwrap_or(0);

    let mut kept = 0usize;
    while kept < declared_n
        && effective.contains_key(&key_var(kept))
        && effective.contains_key(&value_var(kept))
    {
        kept += 1;
    }
    // Canonical form matters: git parses the count itself, and a value we
    // accepted only after trimming ("2 ") is not one we can promise it takes.
    if kept > 0 && kept == declared_n && *declared_raw == kept.to_string() {
        return None;
    }

    let keys = (0..kept)
        .filter_map(|i| effective.get(&key_var(i)).cloned())
        .collect();
    let (set, remove) = if kept == 0 {
        (
            Vec::new(),
            effective
                .keys()
                .filter(|k| is_protocol_var(k))
                .cloned()
                .collect(),
        )
    } else {
        (vec![(COUNT.to_string(), kept.to_string())], Vec::new())
    };
    Some(Repair {
        declared: declared_raw.clone(),
        kept,
        set,
        remove,
        keys,
    })
}

/// The count a pair vector declares, if it carries one.
pub fn injected_count(applied: &[(String, String)]) -> Option<&str> {
    applied
        .iter()
        .find(|(k, _)| k == COUNT)
        .map(|(_, v)| v.as_str())
}

/// The config key names a pair vector injects — the values of its
/// `GIT_CONFIG_KEY_n` entries, which are key names and hold no secret.
pub fn injected_keys(applied: &[(String, String)]) -> Vec<&str> {
    applied
        .iter()
        .filter(|(k, _)| k.starts_with(KEY_PREFIX))
        .map(|(_, v)| v.as_str())
        .collect()
}

/// Two independently-built sets meeting in one child, *and losing entries by
/// it*: `GIT_CONFIG_COUNT` is a single global slot per process, so an applied
/// set does not merge with an inherited one — it replaces indices
/// `0..applied`, and anything the inherited set had at `applied..inherited`
/// stops being read at all. Returns the two counts only when the inherited
/// count is the larger one, which is the only case where something is
/// actually dropped: applying a set of equal or greater length overwrites
/// entries the caller meant to overwrite, which is not a hazard and must not
/// be reported as one.
pub fn collision<'a>(
    inherited_count: Option<&'a str>,
    applied: &'a [(String, String)],
) -> Option<(&'a str, &'a str)> {
    let inherited = inherited_count?;
    let declared = injected_count(applied)?;
    let lost = inherited.trim().parse::<usize>().ok()? > declared.trim().parse::<usize>().ok()?;
    lost.then_some((inherited, declared))
}

/// One line per injection, so a recurrence has something to correlate
/// against: what set is going into which child, plus a `warn` when it is
/// landing on top of an inherited one. Key names only, never a value.
pub fn log_injection(child: &str, applied: &[(String, String)]) {
    let Some(declared) = injected_count(applied) else {
        return;
    };
    tracing::debug!(
        child = %child,
        declared = %declared,
        keys = %injected_keys(applied).join(","),
        "injecting a GIT_CONFIG_* set"
    );
    let inherited = std::env::var(COUNT).ok();
    if let Some((inherited, applied)) = collision(inherited.as_deref(), applied) {
        tracing::warn!(
            child = %child,
            inherited = %inherited,
            applied = %applied,
            "a shorter GIT_CONFIG_* set is being applied over a longer inherited one; GIT_CONFIG_COUNT is one global slot, so the inherited entries from the new count onwards stop being read and whatever credential they carried is silently gone"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn well_formed(n: usize) -> Vec<(String, String)> {
        let mut pairs = vec![(COUNT.to_string(), n.to_string())];
        for i in 0..n {
            pairs.push((key_var(i), format!("credential.https://h/{i}.helper")));
            pairs.push((value_var(i), format!("!f{i}")));
        }
        pairs
    }

    fn map(pairs: &[(String, String)]) -> BTreeMap<String, String> {
        pairs.iter().cloned().collect()
    }

    #[test]
    fn protocol_vars_are_the_count_and_its_indexed_pairs_only() {
        assert!(is_protocol_var(COUNT));
        assert!(is_protocol_var("GIT_CONFIG_KEY_0"));
        assert!(is_protocol_var("GIT_CONFIG_VALUE_12"));
        // File-scope vars are unrelated to the count and must survive a wipe.
        assert!(!is_protocol_var("GIT_CONFIG_GLOBAL"));
        assert!(!is_protocol_var("GIT_CONFIG_SYSTEM"));
        assert!(!is_protocol_var("GIT_CONFIG_NOSYSTEM"));
        assert!(!is_protocol_var("GIT_CONFIG_KEY_"));
        assert!(!is_protocol_var("GIT_CONFIG_KEY_A"));
        assert!(!is_protocol_var("PATH"));

        let picked = protocol_vars([("PATH", "/bin"), ("GIT_CONFIG_KEY_0", "credential.helper")]);
        assert_eq!(picked.len(), 1);
        assert!(picked.contains_key("GIT_CONFIG_KEY_0"));
    }

    /// The §2 matrix of the spec, which is where the fix's whole design comes
    /// from: every env git rejects is repaired, every env git accepts is left
    /// exactly as it is.
    #[test]
    fn the_measured_git_matrix_decides_every_case() {
        // Truncated tail — the reported failure, verbatim.
        let repair = inspect(&env(&[
            (COUNT, "2"),
            ("GIT_CONFIG_KEY_0", "credential.https://h/.helper"),
            ("GIT_CONFIG_VALUE_0", ""),
        ]))
        .expect("a count of 2 with one pair is fatal to git");
        assert_eq!(repair.kept, 1);
        assert_eq!(repair.declared, "2");
        assert_eq!(repair.set, vec![(COUNT.to_string(), "1".to_string())]);
        assert!(repair.remove.is_empty());
        assert_eq!(repair.keys, vec!["credential.https://h/.helper"]);

        // KEY_1 present, VALUE_1 missing: a pair is both halves or neither.
        let repair = inspect(&env(&[
            (COUNT, "2"),
            ("GIT_CONFIG_KEY_0", "a"),
            ("GIT_CONFIG_VALUE_0", ""),
            ("GIT_CONFIG_KEY_1", "b"),
        ]))
        .expect("a half pair is fatal to git");
        assert_eq!(repair.kept, 1);

        // A count with no pairs at all wipes the set: no stray count, and the
        // child falls back to ambient auth, which still works.
        let repair = inspect(&env(&[(COUNT, "2"), ("GIT_CONFIG_KEY_1", "b")]))
            .expect("a count with no index 0 is fatal to git");
        assert_eq!(repair.kept, 0);
        assert!(repair.set.is_empty());
        assert_eq!(repair.remove, vec![COUNT, "GIT_CONFIG_KEY_1"]);
        assert!(repair.keys.is_empty());

        // Non-numeric and empty counts are zero pairs, so they wipe too.
        for bogus in ["abc", "", "-1", "2 pairs"] {
            let repair = inspect(&env(&[
                (COUNT, bogus),
                ("GIT_CONFIG_KEY_0", "a"),
                ("GIT_CONFIG_VALUE_0", ""),
            ]))
            .unwrap_or_else(|| panic!("count {bogus:?} must not reach a child"));
            assert_eq!(repair.kept, 0, "count {bogus:?}");
            assert_eq!(
                repair.remove,
                vec![COUNT, "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"],
                "count {bogus:?}"
            );
        }

        // Well formed: passed through byte for byte.
        assert_eq!(inspect(&map(&well_formed(2))), None);
        assert_eq!(inspect(&map(&well_formed(1))), None);

        // An over-long tail is what git already ignores. Clamping is licence
        // to repair a fatal set, not to rewrite a valid one.
        let mut tail = map(&well_formed(1));
        tail.insert("GIT_CONFIG_KEY_1".into(), "stale".into());
        tail.insert("GIT_CONFIG_VALUE_1".into(), "stale".into());
        assert_eq!(inspect(&tail), None);

        // No count: pairs alone are inert, git never reads them.
        assert_eq!(
            inspect(&env(&[
                ("GIT_CONFIG_KEY_0", "a"),
                ("GIT_CONFIG_VALUE_0", "")
            ])),
            None
        );
        // Nothing at all.
        assert_eq!(inspect(&env(&[])), None);
    }

    /// `COUNT=0` is inert to git, but it is still a stray count with no pairs
    /// behind it — the acceptance criterion is that a child ends up with a
    /// usable set or none at all.
    #[test]
    fn a_zero_count_leaves_no_git_config_var_behind() {
        let repair = inspect(&env(&[(COUNT, "0"), ("GIT_CONFIG_GLOBAL", "/etc/gc")]))
            .expect("a bare count is not a set");
        assert_eq!(repair.kept, 0);
        // The file-scope var is not part of the protocol and survives.
        assert_eq!(repair.remove, vec![COUNT]);
    }

    /// A count only a lenient parser accepts is normalised rather than
    /// trusted: git parses it itself and we cannot promise it agrees.
    #[test]
    fn a_non_canonical_count_is_rewritten() {
        let repair = inspect(&env(&[
            (COUNT, " 1"),
            ("GIT_CONFIG_KEY_0", "credential.helper"),
            ("GIT_CONFIG_VALUE_0", ""),
        ]))
        .expect("' 1' is not a count we can hand to git as is");
        assert_eq!(repair.kept, 1);
        assert_eq!(repair.set, vec![(COUNT.to_string(), "1".to_string())]);
    }

    #[test]
    fn injection_reports_the_count_and_key_names() {
        let pairs = well_formed(2);
        assert_eq!(injected_count(&pairs), Some("2"));
        assert_eq!(
            injected_keys(&pairs),
            vec![
                "credential.https://h/0.helper",
                "credential.https://h/1.helper"
            ]
        );
        assert_eq!(injected_count(&[]), None);
        assert!(injected_keys(&[]).is_empty());
    }

    /// Two independently-built sets in one child: nothing merges them, so the
    /// only defence is noticing. Noticing has to be *accurate* — a warning
    /// that fires whenever two sets meet would cry wolf on every ordinary
    /// spawn, since inheritance makes meeting the default. Entries are only
    /// lost when the inherited set is the longer one.
    #[test]
    fn a_collision_is_reported_only_when_the_inherited_set_is_longer() {
        // Inherited 2, applied 1: the inherited index 1 stops being read.
        assert_eq!(collision(Some("2"), &well_formed(1)), Some(("2", "1")));
        // Equal or longer: every inherited entry is overwritten by one the
        // caller meant to apply. Nothing is dropped, so nothing is reported.
        assert_eq!(collision(Some("1"), &well_formed(1)), None);
        assert_eq!(collision(Some("1"), &well_formed(4)), None);
        // Nothing to collide with, or nothing being applied.
        assert_eq!(collision(None, &well_formed(1)), None);
        assert_eq!(collision(Some("2"), &[]), None);
        // A count neither side can parse says nothing about what is lost; the
        // guard repairs that env on its own account.
        assert_eq!(collision(Some("two"), &well_formed(1)), None);
    }
}
