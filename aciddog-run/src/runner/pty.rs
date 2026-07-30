use std::io::{Read, Write};

use aciddog_common::gitconfig;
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
    for (k, v) in envs {
        cmd.env(k, v);
    }
    repair_git_config(&mut cmd, bin, envs);

    let child = pair
        .slave
        .spawn_command(cmd)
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

/// Make the child's `GIT_CONFIG_*` set one git will accept, or take it away
/// entirely — never leave a `GIT_CONFIG_COUNT` that names a pair that is not
/// there, which costs the harness *every* git command it would run.
///
/// `iter_full_env_as_str` is the effective child env (`CommandBuilder` seeds
/// itself from `environ` and `as_command` clears and re-applies the lot), so
/// what the guard sees is exactly what git will read — inherited pairs
/// included. The rule itself lives in `aciddog_common::gitconfig`; only these
/// six lines are per-crate, because the bridge's own PTY spawner is on a
/// different `portable-pty` major and its `CommandBuilder` is a different type.
fn repair_git_config(cmd: &mut CommandBuilder, bin: &str, envs: &[(String, String)]) {
    let child = format!("harness {bin}");
    gitconfig::log_injection(&child, envs);
    let effective = gitconfig::protocol_vars(cmd.iter_full_env_as_str());
    let Some(repair) = gitconfig::inspect(&effective) else {
        return;
    };
    repair.log(&child);
    for (k, v) in &repair.set {
        cmd.env(k, v);
    }
    for k in &repair.remove {
        cmd.env_remove(k);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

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
