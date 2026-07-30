use std::collections::BTreeMap;
use std::io::{Read, Write};

use aciddog_common::gitconfig::{self, CommandEnv};
use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

pub struct PtySession {
    pub master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

pub fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Spawn `bin args...` on a fresh PTY of the given size. The slave end is
/// dropped after spawn so the master reader sees EOF when the child exits.
///
/// `CommandBuilder` seeds the child from this process's environment, so the
/// identity of whoever spawned *us* would otherwise reach the harness and every
/// `aciddog-task` command it runs. Scrub first, then apply `envs` — the
/// harness's identity is exactly what this session owns and nothing else
/// (`env_keys`, t-4593a4d222d6).
///
/// The same inheritance is why the `GIT_CONFIG_*` guard runs here and not only
/// in the bridge: a truncated set anywhere in this process's ancestry takes git
/// away from the harness entirely, whoever our parent happens to be
/// (t-51e53d5a3f64).
pub fn spawn(
    bin: &str,
    args: &[String],
    pty_size: PtySize,
    envs: &[(String, String)],
) -> Result<PtySession> {
    let pty_system = native_pty_system();
    let pair = pty_system.openpty(pty_size).context("failed to open pty")?;

    let mut cmd = CommandBuilder::new(bin);
    cmd.args(args);
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }
    for key in super::env_keys::IDENTITY_KEYS {
        cmd.env_remove(key);
    }
    let label = format!("harness {bin}");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    // One debug line naming the set this spawn injects, plus a warning when it
    // lands on a longer inherited one, whose entries then stop being read.
    //
    // Here, where the pairs go on, rather than threaded to the guard as a
    // second argument: the guard's subject is the *effective* set and never the
    // applied vector, so carrying that vector as far as the seal made it a
    // log-only parameter in every signature between the two (#40, #41).
    gitconfig::log_injection(&label, envs);
    // Last, after every pair is on the builder — the guard decides over the
    // effective set, so anything applied after it would slip past. `seal`
    // consumes the builder to make that a type error rather than a comment.
    let sealed = gitconfig::seal(HarnessCommand(cmd), &label);

    let child = sealed
        .spawn_with(|cmd| pair.slave.spawn_command(cmd.0))
        .with_context(|| format!("failed to spawn {bin}"))?;
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .context("failed to clone pty reader")?;
    let writer = pair
        .master
        .take_writer()
        .context("failed to take pty writer")?;

    Ok(PtySession {
        master: pair.master,
        child,
        reader,
        writer,
    })
}

/// This crate's `portable-pty` builder spoken in the guard's vocabulary, so that
/// the `GIT_CONFIG_*` rule can live in `aciddog_common::gitconfig` alone — it
/// used to be hand-copied here, and a copy of a rule is a copy that can drift
/// away from the one the bridge enforces one hop upstream (t-51e53d5a3f64).
///
/// A newtype rather than a bare `impl CommandEnv for CommandBuilder`, for the
/// same reason the copy existed at all: this crate is on `portable-pty` 0.9
/// while the bridge's PTY sessions are on 0.8, so there are two unrelated
/// `CommandBuilder` types and aciddog-common may depend on neither. Both the
/// trait and the type are therefore foreign here and the orphan rule forbids
/// the direct impl; the wrapper is the whole of what a per-crate share of the
/// guard now costs.
struct HarnessCommand(CommandBuilder);

impl CommandEnv for HarnessCommand {
    /// `iter_full_env_as_str` *is* the effective child env — `CommandBuilder`
    /// seeds itself from `environ` and `as_command` clears and re-applies the
    /// lot — so no overlay onto `std::env::vars` is needed here, unlike a tokio
    /// `Command`, which carries only its deltas.
    fn effective_git_config(&self) -> BTreeMap<String, String> {
        gitconfig::protocol_vars(self.0.iter_full_env_as_str())
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.0.env(key, value);
    }

    fn remove_env(&mut self, key: &str) {
        self.0.env_remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`CommandEnv`]'s contract is the *effective* set — what the child will
    /// actually read, inherited entries included — and honouring it is this
    /// crate's whole share of the guard. Reporting the pairs the caller applied
    /// instead would prove nothing: that vector is atomic by construction, and
    /// it was an **inherited** fragment that took git away from a session
    /// entirely (t-51e53d5a3f64).
    ///
    /// `CommandBuilder` seeds itself from `environ`, so a fresh builder must
    /// report this process's own set verbatim, and `set_env`/`remove_env` must
    /// land on top of it — a removal reaching only the applied entry would
    /// leave the inherited one for git to choke on.
    #[test]
    fn the_command_env_impl_reports_what_the_child_would_read() {
        let ambient = gitconfig::protocol_vars(std::env::vars());
        assert_eq!(
            HarnessCommand(CommandBuilder::new("/bin/true")).effective_git_config(),
            ambient,
            "a fresh builder already carries the environment it will hand on"
        );

        let mut cmd = HarnessCommand(CommandBuilder::new("/bin/true"));
        cmd.set_env(gitconfig::COUNT, "7");
        assert_eq!(
            cmd.effective_git_config()
                .get(gitconfig::COUNT)
                .map(String::as_str),
            Some("7"),
            "an applied pair overrides the inherited one"
        );
        cmd.remove_env(gitconfig::COUNT);
        assert!(
            !cmd.effective_git_config().contains_key(gitconfig::COUNT),
            "a removal has to take the inherited entry with it, not only the applied one"
        );
    }

    /// A truncated set in the harness's own ancestry is what the reported
    /// session had: `GIT_CONFIG_COUNT` naming pairs that are not there, which
    /// makes git refuse every command before doing any work. The harness must
    /// spawn with a set git accepts however broken the inherited one is —
    /// including when this test's own env carries a (well-formed) set of its
    /// own, which is why the assertion is the invariant rather than a number.
    #[test]
    fn spawn_repairs_a_truncated_git_config_set() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir.path())
                .status()
                .expect("run git")
                .success(),
            "git init"
        );

        let script = format!(
            "cd '{root}'; env | grep '^GIT_CONFIG_' > env.txt; git rev-parse --git-dir > git.txt 2>&1; echo $? > code.txt"
        );
        // Over-count with no pairs of its own: fatal to git as it stands.
        let envs = vec![(gitconfig::COUNT.to_string(), "20".to_string())];
        let mut session =
            spawn("/bin/sh", &["-c".to_string(), script], size(24, 80), &envs).expect("spawn sh");
        session.child.wait().expect("wait for sh");

        let dumped = std::fs::read_to_string(dir.path().join("env.txt")).unwrap_or_default();
        let effective: BTreeMap<String, String> = gitconfig::protocol_vars(
            dumped
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the child kept the truncated count: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the child's set still needs repairing: {effective:?}"
        );

        let code = std::fs::read_to_string(dir.path().join("code.txt")).unwrap_or_default();
        let out = std::fs::read_to_string(dir.path().join("git.txt")).unwrap_or_default();
        assert_eq!(code.trim(), "0", "git failed in the child: {out}");
        assert!(out.contains(".git"), "unexpected git output: {out}");
    }
}
