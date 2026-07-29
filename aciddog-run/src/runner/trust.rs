//! First-frame trust-gate suppression for aciddog-spawned harness sessions.
//!
//! Claude Code asks "Quick safety check: Is this a project you created or one
//! you trust?" the first time it starts in a directory it has never seen, and
//! then blocks on that selector forever. Nobody answers it in a headless
//! session: the session registers with the task daemon, the card shows an
//! assigned working agent, and no work ever happens (the failure mode behind
//! the 75-session leak in t-ecfdc38867cd). Every ticket worktree
//! (`<repo>/.tree/t-*`) is a brand-new path, so it can fire on any
//! legitimately-spawned session.
//!
//! `--dangerously-skip-permissions` does **not** suppress this gate, and
//! Claude Code's only documented suppression is non-interactive mode (`-p` /
//! non-TTY) — incompatible with a runner that deliberately drives the
//! interactive TUI in a PTY. What does work is the state file claude keeps its
//! own answer in: `projects["<abs path>"].hasTrustDialogAccepted = true`.
//! Trust is inherited by descendants, so one entry for the workspace root
//! covers every current and future worktree beneath it.
//!
//! ## Where the entry goes
//!
//! The state file is `$CLAUDE_CONFIG_DIR/.claude.json`, else
//! `$HOME/.claude.json`, resolved against the *child's* environment. This
//! matters: `aciddog-subman` gives a subscription-backed session a private
//! config dir whose `.claude.json` is a deliberate copy, not a symlink
//! (`aciddog-subman/src/isolate.rs`), so trust accepted inside such a session
//! dies with its credential workspace and seeding `~/.claude.json` would never
//! reach it.
//!
//! ## Security
//!
//! Auto-trusting a path is only acceptable because these sessions are already
//! launched with `--dangerously-skip-permissions` into workspace-controlled
//! checkouts created by aciddog itself. The seed therefore:
//!
//! - writes into the *session's* config, not necessarily the human's global one;
//! - trusts the narrowest sensible root — the aciddog workspace root when the
//!   cwd is inside one, otherwise just the cwd;
//! - refuses `/`, `$HOME`, and any ancestor of `$HOME`, so a session that
//!   lands somewhere it should not (see t-5fc2a90076df's `cwd '/'` bug) is
//!   left to fail loudly rather than being papered over.

use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::dirs::{Dirs, ensure_private_dir};

/// Marker file at the root of an aciddog workspace (`repo`/`agent`/`package`
/// blocks live in it). Its directory is the stable ancestor of every
/// `<repo>/.tree/<worktree>` checkout.
const WORKSPACE_MARKER: &str = "workspace.wcl";

/// The key claude records a folder-trust acceptance under.
const TRUST_KEY: &str = "hasTrustDialogAccepted";

/// Serializes trust writes across sibling sessions, which can share one
/// credential workspace (and therefore one state file). Kept in the runtime
/// dir rather than beside the state file so seeding never drops a lock file
/// into the human's `$HOME`.
const LOCK: &str = "trust.lock";

/// What [`seed`] did. Returned for logging and tests; the caller never fails a
/// spawn over it — a session that cannot be seeded is no worse off than
/// before this existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// This harness has no trust gate the runner knows how to pre-answer.
    Unsupported,
    /// The resolved path is not a safe thing to trust; nothing was written.
    Refused(String),
    /// The cwd or an ancestor already carries the flag; nothing was written.
    AlreadyTrusted(PathBuf),
    /// Trust seeded for this root.
    Seeded(PathBuf),
    /// Seeding was attempted and failed (unreadable/unwritable state file,
    /// unexpected JSON shape, ...).
    Failed(String),
}

/// The value the *child* will see for `key`: the runner's explicit override
/// wins, otherwise it inherits the runner's own environment (`portable_pty`
/// spawns with the parent environment plus `envs`).
fn child_env(envs: &[(String, String)], key: &str) -> Option<String> {
    envs.iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(key).ok())
        .filter(|value| !value.is_empty())
}

/// Pre-answer the harness's first-run folder-trust gate for `cwd`, logging
/// what happened. Must run before the harness is spawned.
pub fn seed(harness: &str, cwd: &Path, dirs: &Dirs, envs: &[(String, String)]) -> Outcome {
    let config_dir = child_env(envs, "CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let home = child_env(envs, "HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs.home.clone());
    let outcome = seed_at(harness, cwd, &home, config_dir.as_deref(), &dirs.runtime);
    match &outcome {
        Outcome::Unsupported => {}
        Outcome::Refused(reason) => {
            // Loud on purpose: the only way here is a session that landed
            // somewhere it has no business being.
            tracing::error!(harness, cwd = %cwd.display(), "refusing to pre-trust: {reason}");
        }
        Outcome::AlreadyTrusted(root) => {
            tracing::debug!(harness, root = %root.display(), "folder trust already recorded");
        }
        Outcome::Seeded(root) => {
            tracing::info!(harness, root = %root.display(), "pre-accepted the folder-trust prompt");
        }
        Outcome::Failed(error) => {
            tracing::warn!(harness, cwd = %cwd.display(), "could not pre-trust: {error}");
        }
    }
    outcome
}

/// The environment-free half of [`seed`], so every branch is unit testable.
fn seed_at(
    harness: &str,
    cwd: &Path,
    home: &Path,
    config_dir: Option<&Path>,
    lock_dir: &Path,
) -> Outcome {
    // Per-harness hook. Codex's gate has the same shape (`[projects."<path>"]
    // trust_level = "trusted"` in `config.toml`) and belongs here too, but is
    // deliberately a follow-up rather than a scope expansion.
    let state_path = match harness {
        "claude" => config_dir
            .map(|dir| dir.join(".claude.json"))
            .unwrap_or_else(|| home.join(".claude.json")),
        _ => return Outcome::Unsupported,
    };
    let root = match trust_root(cwd, home) {
        Ok(root) => root,
        Err(reason) => return Outcome::Refused(reason),
    };

    // Cheap unlocked pre-check: in the steady state the workspace root is
    // already trusted, so the common path takes no lock and writes nothing.
    match read_state(&state_path) {
        Ok(state) => {
            if let Some(trusted) = trusted_ancestor(&state, cwd) {
                return Outcome::AlreadyTrusted(trusted);
            }
        }
        Err(error) => return Outcome::Failed(format!("{error:#}")),
    }

    match write_trust(&state_path, &root, cwd, lock_dir) {
        Ok(true) => Outcome::Seeded(root),
        Ok(false) => Outcome::AlreadyTrusted(root),
        Err(error) => Outcome::Failed(format!("{error:#}")),
    }
}

/// The narrowest path worth trusting for a session in `cwd`: the aciddog
/// workspace root containing it (one entry then covers every `.tree/*`
/// worktree under it), else the cwd itself.
fn trust_root(cwd: &Path, home: &Path) -> Result<PathBuf, String> {
    if !cwd.is_absolute() {
        return Err(format!("session cwd '{}' is not absolute", cwd.display()));
    }
    let root = workspace_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    if root.parent().is_none() {
        return Err(
            "session cwd resolved to '/' — the session was spawned without a working directory"
                .to_string(),
        );
    }
    if home.starts_with(&root) {
        return Err(format!(
            "'{}' is the home directory or an ancestor of it",
            root.display()
        ));
    }
    if root.to_str().is_none() {
        return Err(format!("'{}' is not valid UTF-8", root.display()));
    }
    Ok(root)
}

/// The nearest ancestor of `cwd` (inclusive) that holds a `workspace.wcl`.
fn workspace_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join(WORKSPACE_MARKER).is_file())
        .map(Path::to_path_buf)
}

/// Parse the state file. A missing file is an empty state, not an error —
/// claude creates it on first run.
fn read_state(path: &Path) -> Result<serde_json::Value> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Value::Object(serde_json::Map::new()));
    }
    let state: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not valid JSON", path.display()))?;
    anyhow::ensure!(state.is_object(), "{} is not a JSON object", path.display());
    Ok(state)
}

/// The first of `cwd` or its ancestors already recorded as trusted — claude
/// inherits trust down the tree, so any hit means no gate will fire.
fn trusted_ancestor(state: &serde_json::Value, cwd: &Path) -> Option<PathBuf> {
    let projects = state.get("projects")?.as_object()?;
    for dir in cwd.ancestors() {
        let entry = dir.to_str().and_then(|key| projects.get(key));
        if entry.and_then(|entry| entry.get(TRUST_KEY)) == Some(&serde_json::Value::Bool(true)) {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Merge the trust entry for `root` into the state file. Returns false when a
/// concurrent session got there first. Read-modify-write under an exclusive
/// lock, published by temp-file + rename so a reader never sees a half file
/// and a crash cannot truncate the real one.
fn write_trust(state_path: &Path, root: &Path, cwd: &Path, lock_dir: &Path) -> Result<bool> {
    let _lock = lock(lock_dir)?;
    // Re-read under the lock: a sibling session may have seeded meanwhile.
    let mut state = read_state(state_path)?;
    if trusted_ancestor(&state, cwd).is_some() {
        return Ok(false);
    }

    let root_key = root
        .to_str()
        .context("trust root is not valid UTF-8")?
        .to_string();
    let object = state
        .as_object_mut()
        .expect("read_state enforces an object");
    let projects = object
        .entry("projects")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    anyhow::ensure!(
        projects.is_object(),
        "{}: `projects` is not a JSON object",
        state_path.display()
    );
    let entry = projects
        .as_object_mut()
        .expect("checked above")
        .entry(root_key)
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    anyhow::ensure!(
        entry.is_object(),
        "{}: the entry for {} is not a JSON object",
        state_path.display(),
        root.display()
    );
    entry[TRUST_KEY] = serde_json::Value::Bool(true);

    // Pretty-printed to match how claude writes the file itself; every other
    // key (onboarding, oauth identity, per-project history) is carried
    // through untouched.
    let mut bytes = serde_json::to_vec_pretty(&state).context("failed to serialize trust state")?;
    bytes.push(b'\n');
    write_atomic(state_path, &bytes)?;
    Ok(true)
}

struct TrustLock(std::fs::File);

impl Drop for TrustLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn lock(lock_dir: &Path) -> Result<TrustLock> {
    ensure_private_dir(lock_dir)
        .with_context(|| format!("failed to create {}", lock_dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(lock_dir.join(LOCK))
        .with_context(|| format!("failed to open {}", lock_dir.join(LOCK).display()))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to lock the trust state");
    }
    Ok(TrustLock(file))
}

/// Publish `bytes` at `path` via a same-directory temp file and rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    if !dir.exists() {
        ensure_private_dir(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(".state");
    let tmp = dir.join(format!(".{name}.aciddog-{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to flush {}", tmp.display()))?;
        drop(file);
        std::fs::rename(&tmp, path).with_context(|| format!("failed to publish {}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        lock_dir: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let lock_dir = tmp.path().join("rt");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&lock_dir).unwrap();
        Fixture {
            _tmp: tmp,
            home,
            lock_dir,
        }
    }

    impl Fixture {
        /// `<home>/workspaces/<ws>/<repo>/.tree/<ticket>`, with the workspace
        /// marker in place — the real shape a ticket agent lands in.
        fn worktree(&self, ws: &str, repo: &str, ticket: &str) -> PathBuf {
            let root = self.home.join("workspaces").join(ws);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(WORKSPACE_MARKER), "// workspace\n").unwrap();
            let tree = root.join(repo).join(".tree").join(ticket);
            std::fs::create_dir_all(&tree).unwrap();
            tree
        }

        fn seed(&self, cwd: &Path, config_dir: Option<&Path>) -> Outcome {
            seed_at("claude", cwd, &self.home, config_dir, &self.lock_dir)
        }

        fn state(&self, config_dir: Option<&Path>) -> serde_json::Value {
            let path = config_dir
                .map(|dir| dir.join(".claude.json"))
                .unwrap_or_else(|| self.home.join(".claude.json"));
            read_state(&path).unwrap()
        }
    }

    fn trusted(state: &serde_json::Value, path: &Path) -> bool {
        state["projects"][path.to_str().unwrap()][TRUST_KEY] == json!(true)
    }

    #[test]
    fn a_fresh_state_file_gets_the_workspace_root() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let root = fx.home.join("workspaces/aciddog");

        assert_eq!(fx.seed(&cwd, None), Outcome::Seeded(root.clone()));
        let state = fx.state(None);
        // One entry for the workspace root, not the worktree — claude
        // inherits trust downwards, so every future `.tree/t-*` is covered.
        assert!(trusted(&state, &root));
        assert_eq!(state["projects"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn every_other_key_in_an_existing_state_file_survives() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let state_path = fx.home.join(".claude.json");
        std::fs::write(
            &state_path,
            serde_json::to_vec_pretty(&json!({
                "numStartups": 7,
                "oauthAccount": {"emailAddress": "human@example.com"},
                "projects": {
                    "/elsewhere": {"history": ["a", "b"], "hasTrustDialogAccepted": true},
                },
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(matches!(fx.seed(&cwd, None), Outcome::Seeded(_)));
        let state = fx.state(None);
        assert_eq!(state["numStartups"], json!(7));
        assert_eq!(state["oauthAccount"]["emailAddress"], "human@example.com");
        assert_eq!(
            state["projects"]["/elsewhere"]["history"],
            json!(["a", "b"])
        );
        assert!(trusted(&state, &fx.home.join("workspaces/aciddog")));
    }

    #[test]
    fn an_already_trusted_ancestor_is_left_alone() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let root = fx.home.join("workspaces/aciddog");
        let state_path = fx.home.join(".claude.json");
        let original = serde_json::to_vec_pretty(&json!({
            "projects": {root.to_str().unwrap(): {"hasTrustDialogAccepted": true}},
        }))
        .unwrap();
        std::fs::write(&state_path, &original).unwrap();

        assert_eq!(fx.seed(&cwd, None), Outcome::AlreadyTrusted(root));
        // Byte-identical: no rewrite at all, and no lock file dropped next
        // to the state file.
        assert_eq!(std::fs::read(&state_path).unwrap(), original);
    }

    #[test]
    fn seeding_is_idempotent() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let root = fx.home.join("workspaces/aciddog");

        assert_eq!(fx.seed(&cwd, None), Outcome::Seeded(root.clone()));
        assert_eq!(fx.seed(&cwd, None), Outcome::AlreadyTrusted(root.clone()));
        // A sibling worktree under the same root reuses the one entry.
        let sibling = fx.worktree("aciddog", "aciddog", "t-def");
        assert_eq!(fx.seed(&sibling, None), Outcome::AlreadyTrusted(root));
        assert_eq!(fx.state(None)["projects"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn a_cwd_outside_any_workspace_trusts_only_itself() {
        let fx = fixture();
        let cwd = fx.home.join("scratch/project");
        std::fs::create_dir_all(&cwd).unwrap();

        assert_eq!(fx.seed(&cwd, None), Outcome::Seeded(cwd.clone()));
        assert!(trusted(&fx.state(None), &cwd));
    }

    #[test]
    fn the_root_directory_is_refused() {
        let fx = fixture();
        // t-5fc2a90076df's bug: a session spawned with no working directory.
        // Papering over it here would hide the real fault.
        assert!(matches!(
            fx.seed(Path::new("/"), None),
            Outcome::Refused(reason) if reason.contains("'/'")
        ));
        assert!(!fx.home.join(".claude.json").exists());
    }

    #[test]
    fn the_home_directory_and_its_ancestors_are_refused() {
        let fx = fixture();
        assert!(matches!(
            fx.seed(&fx.home.clone(), None),
            Outcome::Refused(_)
        ));
        assert!(matches!(
            fx.seed(fx.home.parent().unwrap(), None),
            Outcome::Refused(_)
        ));
        assert!(!fx.home.join(".claude.json").exists());
    }

    #[test]
    fn a_relative_cwd_is_refused() {
        let fx = fixture();
        assert!(matches!(
            fx.seed(Path::new("relative/path"), None),
            Outcome::Refused(_)
        ));
    }

    #[test]
    fn an_isolated_config_dir_is_seeded_and_the_human_config_is_untouched() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let root = fx.home.join("workspaces/aciddog");
        // What `creds::materialize` hands back for a subman-backed session:
        // its own copy of `.claude.json`, which trust must land in.
        let config_dir = fx.home.join("iso/claude/.claude");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join(".claude.json"),
            br#"{"hasCompletedOnboarding": true, "projects": {}}"#,
        )
        .unwrap();

        assert_eq!(
            fx.seed(&cwd, Some(&config_dir)),
            Outcome::Seeded(root.clone())
        );
        let state = fx.state(Some(&config_dir));
        assert_eq!(state["hasCompletedOnboarding"], json!(true));
        assert!(trusted(&state, &root));
        // Acceptance: the human's own config is not written by a spawn.
        assert!(!fx.home.join(".claude.json").exists());
    }

    #[test]
    fn a_missing_isolated_state_file_is_created() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let config_dir = fx.home.join("iso/claude/.claude");

        assert!(matches!(
            fx.seed(&cwd, Some(&config_dir)),
            Outcome::Seeded(_)
        ));
        assert!(trusted(
            &fx.state(Some(&config_dir)),
            &fx.home.join("workspaces/aciddog")
        ));
    }

    #[test]
    fn a_corrupt_state_file_fails_without_clobbering_it() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let state_path = fx.home.join(".claude.json");
        std::fs::write(&state_path, b"{not json").unwrap();

        assert!(matches!(fx.seed(&cwd, None), Outcome::Failed(_)));
        assert_eq!(std::fs::read(&state_path).unwrap(), b"{not json");
    }

    #[test]
    fn other_harnesses_are_left_alone() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        for harness in ["codex", "copilot", "pi", "omp"] {
            assert_eq!(
                seed_at(harness, &cwd, &fx.home, None, &fx.lock_dir),
                Outcome::Unsupported
            );
        }
        assert!(!fx.home.join(".claude.json").exists());
    }

    #[test]
    fn the_nearest_workspace_marker_wins() {
        let fx = fixture();
        let outer = fx.home.join("workspaces/aciddog");
        let inner = outer.join("nested");
        std::fs::create_dir_all(inner.join("deep")).unwrap();
        std::fs::write(outer.join(WORKSPACE_MARKER), "").unwrap();
        std::fs::write(inner.join(WORKSPACE_MARKER), "").unwrap();

        assert_eq!(trust_root(&inner.join("deep"), &fx.home).unwrap(), inner);
    }

    #[test]
    fn the_state_file_is_written_privately() {
        use std::os::unix::fs::PermissionsExt;

        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        assert!(matches!(fx.seed(&cwd, None), Outcome::Seeded(_)));
        let mode = std::fs::metadata(fx.home.join(".claude.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // The temp file is never left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&fx.home)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind");
    }

    #[test]
    fn the_child_environment_wins_over_the_runners_own() {
        let envs = vec![
            ("CLAUDE_CONFIG_DIR".to_string(), "/iso/first".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), "/iso/last".to_string()),
        ];
        assert_eq!(
            child_env(&envs, "CLAUDE_CONFIG_DIR").as_deref(),
            Some("/iso/last")
        );
        assert_eq!(child_env(&envs, "NOT_SET_ANYWHERE_XYZ"), None);
        assert_eq!(
            child_env(&[("EMPTY".to_string(), String::new())], "EMPTY"),
            None
        );
    }
}
