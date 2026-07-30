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
//!
//! [`seal`] is the only way to apply that repair, and since #41 it is the only
//! way there is. The rule used to exist as six lines — inspect, then loop over
//! `set`, then loop over `remove` — hand-copied into three crates, each free to
//! run them at the wrong moment; the copies are gone and what is left is one
//! implementation over the [`CommandEnv`] trait, so the tokio builder and the
//! two portable-pty builders (on majors that cannot agree) all pass through the
//! same six lines. The ordering rule — guard *last*, after every environment
//! pair — is a property of [`Sealed`] rather than a comment at the call site:
//! `seal` consumes the command and hands back one with no `set_env` on it.
//!
//! What stays public is deliberately only the *read* half. [`inspect`],
//! [`protocol_vars`] and [`Repair`]'s `declared`/`kept`/`keys` answer "would
//! git refuse this environment, and over what?", which is what a test asserting
//! a spawn site is safe needs and what a report needs. `Repair`'s `set` and
//! `remove` — the ingredients of *applying* one — are private, so the fourth
//! hand-rolled copy cannot be written (#41).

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
/// parseable. Produced by [`inspect`], applied by [`seal`] and by nothing else.
///
/// The two fields that say *what to write* are private, and that is the whole
/// of #41's "the three copies of applying a repair are one": handing them out
/// is handing out an invitation to run the six lines again, at whatever moment
/// the new site picks — and picking the wrong moment (before a last `env` call)
/// is the failure this guard exists for. The public fields are the ones that
/// only *describe* the damage, for a log line or an assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repair {
    /// `GIT_CONFIG_COUNT` exactly as the child would have seen it.
    pub declared: String,
    /// Pairs actually present as a contiguous prefix — the repaired count.
    pub kept: usize,
    /// Variables to set on the child. Applied by [`seal`]; see the type's note
    /// on why no caller gets to apply them itself.
    set: Vec<(String, String)>,
    /// Variables to remove from the child. Private for the same reason as
    /// [`Repair::set`].
    remove: Vec<String>,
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
///
/// Private since #41: [`log_injection`] and [`collision`] are the two questions
/// anyone ever asked it, and both live here. A caller holding its own pair
/// vector already knows what count it put in.
fn injected_count(applied: &[(String, String)]) -> Option<&str> {
    applied
        .iter()
        .find(|(k, _)| k == COUNT)
        .map(|(_, v)| v.as_str())
}

/// The config key names a pair vector injects — the values of its
/// `GIT_CONFIG_KEY_n` entries, which are key names and hold no secret.
///
/// Private since #41, with [`injected_count`]: its one purpose is the debug
/// line [`log_injection`] writes.
fn injected_keys(applied: &[(String, String)]) -> Vec<&str> {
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

/* -------------------------- the sealed command --------------------------- */

/// A command builder the guard can read and rewrite: the three operations it
/// needs of a child, and nothing else.
///
/// It is a trait because there is no single command type to be generic over.
/// Three unrelated builders spawn git-capable children in this tree —
/// `tokio::process::Command` for the bridge's async spawns, and
/// `portable_pty::CommandBuilder` on **two different majors**, one for the
/// bridge's PTY sessions and one for aciddog-run's harness, which cannot agree
/// on a version. That split is precisely why the six guard lines were copied
/// into three crates instead of shared: there was no type to name. A trait
/// over "a thing whose environment can be read and written" is the shape that
/// lets the rule be written once and the copies converge on it.
///
/// aciddog-common depends on neither tokio nor portable-pty and must not, so
/// the implementations live in the crates that own those builders.
pub trait CommandEnv {
    /// Every protocol variable the child would **actually read**: the
    /// environment it inherits, overlaid with whatever this builder sets or
    /// removes.
    ///
    /// The overlay is the whole point, and it is the implementer's job because
    /// only the implementer knows the builder's semantics — `CommandBuilder`
    /// seeds itself from `environ` and re-applies the lot, so
    /// `iter_full_env_as_str` *is* the effective set, while a tokio `Command`
    /// carries only the deltas and has to be overlaid on `std::env::vars`.
    /// Returning the vector the caller applied instead would prove nothing:
    /// that vector is atomic by construction, and it was an *inherited*
    /// fragment that cost one session every git command it ran
    /// (t-51e53d5a3f64).
    ///
    /// [`protocol_vars`] does the filtering; an implementation is expected to
    /// hand its env through it rather than re-deriving which names matter.
    fn effective_git_config(&self) -> BTreeMap<String, String>;

    /// `env(key, value)` in the builder's own vocabulary.
    fn set_env(&mut self, key: &str, value: &str);

    /// `env_remove(key)` in the builder's own vocabulary.
    fn remove_env(&mut self, key: &str);
}

/// A command whose `GIT_CONFIG_*` set has been guarded, and which therefore
/// can no longer be given an environment pair: `Sealed` exposes no `set_env`,
/// hands out no `&mut`, and can only be built by [`seal`].
///
/// The ordering rule is what this type exists to hold. The guard has to run
/// *last*, after every pair is on the command, because it decides over the
/// effective set and an over-declared `GIT_CONFIG_COUNT` makes git refuse
/// every invocation before doing any work. A guard that runs before a final
/// `env` call is worse than no guard at all: the fatal set survives and the
/// site reads as protected. That rule used to be a comment at each of twelve
/// call sites, and the comment had already been broken once in production.
/// Making the guard *consume* the command turns it into a type error — a
/// spawner that takes `Sealed<C>` cannot be handed an unguarded command, and a
/// guarded one has no `env` left to call. Since #41 there is no un-sealed entry
/// point left to reach for instead, and every spawner in the tree that waits on
/// a child takes `Sealed<C>` in its signature:
///
/// ```
/// use std::collections::BTreeMap;
/// use aciddog_common::gitconfig::{self, CommandEnv};
///
/// #[derive(Default)]
/// struct Cmd(BTreeMap<String, String>);
/// impl CommandEnv for Cmd {
///     fn effective_git_config(&self) -> BTreeMap<String, String> {
///         gitconfig::protocol_vars(self.0.clone())
///     }
///     fn set_env(&mut self, key: &str, value: &str) {
///         self.0.insert(key.to_string(), value.to_string());
///     }
///     fn remove_env(&mut self, key: &str) {
///         self.0.remove(key);
///     }
/// }
///
/// let mut cmd = Cmd::default();
/// cmd.set_env(gitconfig::COUNT, "2"); // a count with no pairs: fatal to git
/// let sealed = gitconfig::seal(cmd, "example child");
/// assert_eq!(sealed.repair().map(|r| r.kept), Some(0));
/// ```
///
/// The same code with one more pair applied *after* the seal does not compile,
/// which is the guarantee — not a lint, not a review note (verified: the
/// rejection is `E0599: no method named set_env found for struct Sealed`, so
/// the case is failing on the seal and not on a typo elsewhere in it):
///
/// ```compile_fail
/// use std::collections::BTreeMap;
/// use aciddog_common::gitconfig::{self, CommandEnv};
///
/// #[derive(Default)]
/// struct Cmd(BTreeMap<String, String>);
/// impl CommandEnv for Cmd {
///     fn effective_git_config(&self) -> BTreeMap<String, String> {
///         gitconfig::protocol_vars(self.0.clone())
///     }
///     fn set_env(&mut self, key: &str, value: &str) {
///         self.0.insert(key.to_string(), value.to_string());
///     }
///     fn remove_env(&mut self, key: &str) {
///         self.0.remove(key);
///     }
/// }
///
/// let mut sealed = gitconfig::seal(Cmd::default(), "example child");
/// sealed.set_env(gitconfig::COUNT, "2"); // no such method on a sealed command
/// ```
#[derive(Debug)]
#[must_use = "a sealed command that is never spawned is a child that never ran"]
pub struct Sealed<C> {
    cmd: C,
    repair: Option<Repair>,
}

impl<C> Sealed<C> {
    /// What the guard had to change, or `None` when git would have accepted
    /// the set as it stood. Already logged by [`seal`]; this is for callers
    /// that want to assert on it or report it further.
    pub fn repair(&self) -> Option<&Repair> {
        self.repair.as_ref()
    }

    /// The guarded command, read-only — for a spawner that needs to log the
    /// program name, and for tests that assert on the env a child would get.
    pub fn command(&self) -> &C {
        &self.cmd
    }

    /// Hand the guarded command to the spawn call. Consuming, and the only way
    /// back to a bare builder: the closure is written at the spawn site and the
    /// command dies with it, so there is no guarded-but-still-mutable value
    /// left lying around for a later `env` call to find.
    /// `|mut cmd| cmd.spawn()` for a tokio command (whose `spawn` wants a
    /// `&mut`, which the closure can make of its own copy),
    /// `|cmd| slave.spawn_command(cmd)` for a PTY.
    pub fn spawn_with<R>(self, spawn: impl FnOnce(C) -> R) -> R {
        spawn(self.cmd)
    }
}

/// Guard `cmd`'s `GIT_CONFIG_*` set and seal it: inspect the **effective** set,
/// clamp or wipe it if git would refuse it, and give back a command nothing
/// further can be applied to.
///
/// This is what the three hand-written entry points used to do — the whole of
/// the difference is that the ordering rule they documented in a comment is
/// here expressed by consuming the command, and since #41 they are gone and
/// this is the only implementation left. Call it after every pair is on the
/// builder, including a definition's own `env`, which can set these variables
/// too.
///
/// `child` names the target in the log lines (`"cron job (workspace ws-1)"`).
///
/// There is no `applied` parameter. Naming the pairs a site injects is the
/// *injection*'s business and the guard's subject is the effective set, never
/// the applied vector — so a site that injects one calls [`log_injection`]
/// where it applies it, rather than threading a log-only argument through every
/// signature between there and the spawn (#40, #41).
///
/// Deliberately a free function rather than a provided method on [`CommandEnv`]:
/// an implementer must not be able to override the guard, only to describe its
/// own environment.
pub fn seal<C: CommandEnv>(mut cmd: C, child: &str) -> Sealed<C> {
    let repair = inspect(&cmd.effective_git_config());
    if let Some(repair) = &repair {
        repair.log(child);
        for (key, value) in &repair.set {
            cmd.set_env(key, value);
        }
        for key in &repair.remove {
            cmd.remove_env(key);
        }
    }
    Sealed { cmd, repair }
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

    /// The guard's whole view of a command — and the proof that [`CommandEnv`]
    /// asks for nothing a command *type* has to supply. Three unrelated
    /// builders have to satisfy it in the tree, none of which aciddog-common
    /// may depend on, so a bare env map standing in for all three is not a
    /// weaker test than the real thing: it is the same surface.
    #[derive(Debug, Default)]
    struct FakeCommand {
        env: BTreeMap<String, String>,
    }

    impl FakeCommand {
        fn new(env: BTreeMap<String, String>) -> Self {
            Self { env }
        }

        /// The protocol set the child would be left with.
        fn git_config(&self) -> BTreeMap<String, String> {
            protocol_vars(self.env.clone())
        }
    }

    impl CommandEnv for FakeCommand {
        fn effective_git_config(&self) -> BTreeMap<String, String> {
            self.git_config()
        }

        fn set_env(&mut self, key: &str, value: &str) {
            self.env.insert(key.to_string(), value.to_string());
        }

        fn remove_env(&mut self, key: &str) {
            self.env.remove(key);
        }
    }

    fn sealed(pairs: &[(&str, &str)]) -> Sealed<FakeCommand> {
        seal(FakeCommand::new(env(pairs)), "test child")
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
    ///
    /// Driven through [`seal`], because the matrix is a claim about the env a
    /// *child* ends up with, and [`inspect`] only computes the delta — the
    /// applying was six copied lines at each call site and therefore the part
    /// no test in this crate could see. Sealing puts both halves under one
    /// assertion, so the env asserted here is the env git would parse.
    #[test]
    fn the_measured_git_matrix_decides_every_case() {
        // Truncated tail — the reported failure, verbatim.
        let s = sealed(&[
            (COUNT, "2"),
            ("GIT_CONFIG_KEY_0", "credential.https://h/.helper"),
            ("GIT_CONFIG_VALUE_0", ""),
        ]);
        let repair = s
            .repair()
            .expect("a count of 2 with one pair is fatal to git");
        assert_eq!(repair.kept, 1);
        assert_eq!(repair.declared, "2");
        assert_eq!(repair.keys, vec!["credential.https://h/.helper"]);
        assert_eq!(
            s.command().git_config(),
            env(&[
                (COUNT, "1"),
                ("GIT_CONFIG_KEY_0", "credential.https://h/.helper"),
                ("GIT_CONFIG_VALUE_0", ""),
            ]),
            "the count clamps to the pairs that are there, which are themselves untouched"
        );

        // KEY_1 present, VALUE_1 missing: a pair is both halves or neither.
        let s = sealed(&[
            (COUNT, "2"),
            ("GIT_CONFIG_KEY_0", "a"),
            ("GIT_CONFIG_VALUE_0", ""),
            ("GIT_CONFIG_KEY_1", "b"),
        ]);
        assert_eq!(s.repair().expect("a half pair is fatal to git").kept, 1);
        assert_eq!(s.command().env[COUNT], "1");

        // A count with no pairs at all wipes the set: no stray count, and the
        // child falls back to ambient auth, which still works.
        let s = sealed(&[(COUNT, "2"), ("GIT_CONFIG_KEY_1", "b")]);
        let repair = s.repair().expect("a count with no index 0 is fatal to git");
        assert_eq!(repair.kept, 0);
        assert!(repair.keys.is_empty());
        assert!(
            s.command().git_config().is_empty(),
            "a set with nothing behind it leaves no protocol var at all"
        );

        // Non-numeric and empty counts are zero pairs, so they wipe too.
        for bogus in ["abc", "", "-1", "2 pairs"] {
            let s = sealed(&[
                (COUNT, bogus),
                ("GIT_CONFIG_KEY_0", "a"),
                ("GIT_CONFIG_VALUE_0", ""),
            ]);
            let repair = s
                .repair()
                .unwrap_or_else(|| panic!("count {bogus:?} must not reach a child"));
            assert_eq!(repair.kept, 0, "count {bogus:?}");
            assert!(
                s.command().git_config().is_empty(),
                "count {bogus:?} must take its pairs with it"
            );
        }

        // Well formed: passed through byte for byte.
        for n in [1, 2] {
            let before = map(&well_formed(n));
            let s = seal(FakeCommand::new(before.clone()), "test child");
            assert!(s.repair().is_none(), "well-formed count of {n}");
            assert_eq!(s.command().env, before, "well-formed count of {n}");
        }

        // An over-long tail is what git already ignores. Clamping is licence
        // to repair a fatal set, not to rewrite a valid one.
        let mut tail = map(&well_formed(1));
        tail.insert("GIT_CONFIG_KEY_1".into(), "stale".into());
        tail.insert("GIT_CONFIG_VALUE_1".into(), "stale".into());
        let s = seal(FakeCommand::new(tail.clone()), "test child");
        assert!(s.repair().is_none());
        assert_eq!(s.command().env, tail);

        // No count: pairs alone are inert, git never reads them.
        let s = sealed(&[("GIT_CONFIG_KEY_0", "a"), ("GIT_CONFIG_VALUE_0", "")]);
        assert!(s.repair().is_none());
        assert_eq!(s.command().git_config().len(), 2);
        // Nothing at all.
        assert!(sealed(&[]).repair().is_none());
    }

    /// `COUNT=0` is inert to git, but it is still a stray count with no pairs
    /// behind it — the acceptance criterion is that a child ends up with a
    /// usable set or none at all.
    #[test]
    fn a_zero_count_leaves_no_git_config_var_behind() {
        let s = sealed(&[(COUNT, "0"), ("GIT_CONFIG_GLOBAL", "/etc/gc")]);
        assert_eq!(s.repair().expect("a bare count is not a set").kept, 0);
        // The file-scope var is not part of the protocol and survives the wipe.
        assert_eq!(s.command().env, env(&[("GIT_CONFIG_GLOBAL", "/etc/gc")]));
    }

    /// A count only a lenient parser accepts is normalised rather than
    /// trusted: git parses it itself and we cannot promise it agrees.
    #[test]
    fn a_non_canonical_count_is_rewritten() {
        let s = sealed(&[
            (COUNT, " 1"),
            ("GIT_CONFIG_KEY_0", "credential.helper"),
            ("GIT_CONFIG_VALUE_0", ""),
        ]);
        assert_eq!(
            s.repair()
                .expect("' 1' is not a count we can hand to git as is")
                .kept,
            1
        );
        assert_eq!(s.command().env[COUNT], "1");
    }

    /// The seal's only exit: the guarded builder, by value, at the spawn call.
    /// A spawner that took the command any other way would be back to trusting
    /// a comment about ordering.
    #[test]
    fn spawning_hands_over_the_guarded_command() {
        let s = sealed(&[(COUNT, "3"), ("GIT_CONFIG_KEY_0", "a")]);
        let spawned = s.spawn_with(|cmd| cmd.git_config());
        assert!(
            spawned.is_empty(),
            "the repair must be on the command the spawn call receives, not only in the Repair"
        );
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
