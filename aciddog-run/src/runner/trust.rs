//! First-frame trust-gate suppression for aciddog-spawned harness sessions.
//!
//! Claude Code asks "Quick safety check: Is this a project you created or one
//! you trust?" the first time it starts in a directory it has never seen, and
//! then blocks on that selector forever. Codex asks "Do you trust the contents
//! of this directory?" in the same situation. Nobody answers either in a
//! headless session: the session registers with the task daemon, the card shows
//! an assigned working agent, and no work ever happens (the failure mode behind
//! the 75-session leak in t-ecfdc38867cd). Every ticket worktree
//! (`<repo>/.tree/t-*`) is a brand-new path, so it can fire on any
//! legitimately-spawned session.
//!
//! Neither harness's autonomy flag suppresses its gate
//! (`--dangerously-skip-permissions`, `--dangerously-bypass-approvals-and-sandbox`),
//! and claude's only documented suppression is non-interactive mode (`-p` /
//! non-TTY) — incompatible with a runner that deliberately drives the
//! interactive TUI in a PTY. What does work is pre-writing the answer into the
//! file the harness keeps it in, before spawn.
//!
//! ## What each harness records, and where
//!
//! | harness | file | key | inherited by descendants? |
//! |---|---|---|---|
//! | claude | `$CLAUDE_CONFIG_DIR/.claude.json`, else `$HOME/.claude.json` | `projects["<abs path>"].hasTrustDialogAccepted = true` | yes, any ancestor |
//! | codex | `$CODEX_HOME/config.toml`, else `$HOME/.codex/config.toml` | `[projects."<abs path>"] trust_level = "trusted"` | **no** — only the cwd or the git repository root containing it |
//!
//! Both are resolved against the *child's* environment. That matters:
//! `aciddog-subman` gives a subscription-backed session a private config dir
//! (`aciddog-subman/src/isolate.rs`, `creds::materialize`), so trust accepted
//! inside such a session dies with its credential workspace and seeding the
//! human's `$HOME` copy would never reach it.
//!
//! The inheritance column is measured, not assumed (t-13131a2bec0e's spec §2.3
//! carries the probe and its controls). It is why the two harnesses resolve
//! different roots: claude gets one entry for the aciddog workspace root, which
//! covers every current and future `.tree/*` checkout under it, while codex has
//! to be given the worktree itself. Seeding a codex ancestor is not a cheaper
//! win, it is a silent no-op.
//!
//! For a session with no credential workspace the file being written is, by
//! definition, the human's own `~/.claude.json` / `~/.codex/config.toml` —
//! that is the file the harness reads, so there is nowhere else to put the
//! answer. Stated plainly because it is the one case where a spawn edits a
//! hand-maintained file: the write adds exactly the one key above, through a
//! comment- and key-preserving merge, and backs off entirely if a human has
//! already set that key to something else.
//!
//! Consequence for codex, no worse option available: without inheritance, such
//! a session adds one `[projects."…/.tree/t-*"]` block per ticket worktree, and
//! worktrees are deleted when their branch merges. Each write therefore also
//! prunes the blocks that can only be our own dead worktrees (see
//! [`dead_worktree_keys`]) so the table stays bounded.
//!
//! ## Security
//!
//! Auto-trusting a path is only acceptable because these sessions are already
//! launched with permissions bypassed into workspace-controlled checkouts
//! created by aciddog itself. The seed therefore:
//!
//! - writes into the *session's* config, not necessarily the human's global one;
//! - trusts the narrowest root the harness will actually honour — never an
//!   arbitrary ancestor;
//! - refuses `/`, `$HOME`, and any ancestor of `$HOME`, so a session that
//!   lands somewhere it should not (see t-5fc2a90076df's `cwd '/'` bug) is
//!   left to fail loudly rather than being papered over;
//! - never overrides a trust setting a human put there themselves: codex's
//!   merge runs without `force`, so a hand-written `trust_level` comes back as
//!   a conflict and the gate is left to show.

use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use aciddog_merge::{Fmt, Written, WrittenKind, merge_settings, parse_to_value, remove_settings};
use anyhow::{Context, Result};
use serde_json::json;

use crate::dirs::{Dirs, ensure_private_dir};

/// Marker file at the root of an aciddog workspace (`repo`/`agent`/`package`
/// blocks live in it). Its directory is the stable ancestor of every
/// `<repo>/.tree/<worktree>` checkout.
const WORKSPACE_MARKER: &str = "workspace.wcl";

/// The key claude records a folder-trust acceptance under.
const TRUST_KEY: &str = "hasTrustDialogAccepted";

/// The key codex records one under, and the value it writes.
const CODEX_TRUST_KEY: &str = "trust_level";
const CODEX_TRUSTED: &str = "trusted";

/// The table both harnesses key their per-directory state by.
const PROJECTS: &str = "projects";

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
    /// Nothing was written, on purpose: either the resolved path is not a safe
    /// thing to trust, or a trust setting aciddog did not write is already
    /// there. Either way the gate is left to show.
    Refused(String),
    /// This path already carries the flag; nothing was written. Claude counts
    /// any ancestor, codex only the cwd and its resolved root.
    AlreadyTrusted(PathBuf),
    /// Trust seeded for this root.
    Seeded(PathBuf),
    /// Seeding was attempted and failed (unreadable/unwritable state file,
    /// unexpected JSON/TOML shape, ...).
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

/// The variable that relocates a harness's whole config directory for an
/// isolated session (`creds::materialize` sets exactly these).
fn config_dir_var(harness: &str) -> Option<&'static str> {
    match harness {
        "claude" => Some("CLAUDE_CONFIG_DIR"),
        "codex" => Some("CODEX_HOME"),
        _ => None,
    }
}

/// Pre-answer the harness's first-run folder-trust gate for `cwd`, logging
/// what happened. Must run before the harness is spawned.
pub fn seed(harness: &str, cwd: &Path, dirs: &Dirs, envs: &[(String, String)]) -> Outcome {
    let config_dir = config_dir_var(harness)
        .and_then(|var| child_env(envs, var))
        .map(PathBuf::from);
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
    let Some(gate) = Gate::for_harness(harness, home, config_dir) else {
        return Outcome::Unsupported;
    };
    let root = match gate.trust_root(cwd, home) {
        Ok(root) => root,
        Err(reason) => return Outcome::Refused(reason),
    };

    // Cheap unlocked pre-check: in the steady state the root is already
    // trusted, so the common path takes no lock and writes nothing.
    match gate.already_trusted(&root, cwd) {
        Ok(Some(trusted)) => return Outcome::AlreadyTrusted(trusted),
        Ok(None) => {}
        Err(error) => return Outcome::Failed(format!("{error:#}")),
    }

    match write_trust(&gate, &root, cwd, lock_dir) {
        Ok(Publish::Wrote) => Outcome::Seeded(root),
        Ok(Publish::AlreadyTrusted(trusted)) => Outcome::AlreadyTrusted(trusted),
        // A human's own setting, not our bug — but the session will still meet
        // the gate, so it is a refusal to write rather than a success.
        Ok(Publish::Conflict(pointer)) => Outcome::Refused(format!(
            "{} carries a trust setting at {pointer} that aciddog did not write; \
             leaving it alone",
            gate.state.display()
        )),
        Err(error) => Outcome::Failed(format!("{error:#}")),
    }
}

/// Which harness's gate is being pre-answered. The two differ only in where
/// the answer lives, how it is looked up, and how it is merged in; the path
/// safety, the lock and the atomic publish are shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Harness {
    Claude,
    Codex,
}

struct Gate {
    harness: Harness,
    /// The file the harness keeps its own answer in.
    state: PathBuf,
}

impl Gate {
    fn for_harness(harness: &str, home: &Path, config_dir: Option<&Path>) -> Option<Gate> {
        let (harness, state) = match harness {
            "claude" => (
                Harness::Claude,
                config_dir
                    .map(|dir| dir.join(".claude.json"))
                    .unwrap_or_else(|| home.join(".claude.json")),
            ),
            // `$CODEX_HOME` *is* the config dir, so the file sits directly in
            // it; without one codex reads `~/.codex/config.toml`.
            "codex" => (
                Harness::Codex,
                config_dir
                    .map(|dir| dir.join("config.toml"))
                    .unwrap_or_else(|| home.join(".codex").join("config.toml")),
            ),
            _ => return None,
        };
        Some(Gate { harness, state })
    }

    /// The narrowest path worth trusting for a session in `cwd` that the
    /// harness will actually honour.
    fn trust_root(&self, cwd: &Path, home: &Path) -> Result<PathBuf, String> {
        if !cwd.is_absolute() {
            return Err(format!("session cwd '{}' is not absolute", cwd.display()));
        }
        let candidate = match self.harness {
            // Claude inherits trust downwards, so one workspace-root entry
            // covers every current and future `.tree/*` checkout.
            Harness::Claude => workspace_root(cwd),
            // Codex honours only the cwd and the git repository root
            // containing it — for a ticket worktree those coincide.
            Harness::Codex => git_root(cwd),
        }
        .unwrap_or_else(|| cwd.to_path_buf());

        match safe_to_trust(&candidate, home) {
            Ok(()) => Ok(candidate),
            // A refused *ancestor* does not have to sink the seed: where
            // `$HOME` is itself a git checkout (dotfiles) `git_root` walks all
            // the way up to it, and refusing there would leave every codex
            // session gated. The cwd is the narrower path anyway.
            Err(_) if candidate != cwd => safe_to_trust(cwd, home).map(|()| cwd.to_path_buf()),
            Err(reason) => Err(reason),
        }
    }

    /// The already-recorded path that means no gate will fire for `cwd`, if
    /// there is one. `root` is what [`Gate::trust_root`] resolved.
    fn already_trusted(&self, root: &Path, cwd: &Path) -> Result<Option<PathBuf>> {
        match self.harness {
            Harness::Claude => Ok(trusted_ancestor(&read_state(&self.state)?, cwd)),
            Harness::Codex => {
                // Exact keys only. Walking ancestors the way claude's lookup
                // does would report AlreadyTrusted off an unrelated
                // grandparent entry and leave the gate armed, because codex
                // does not inherit trust past the git root.
                let projects = codex_projects(&self.state)?;
                Ok([root, cwd]
                    .into_iter()
                    .find(|dir| codex_trusted(&projects, dir))
                    .map(Path::to_path_buf))
            }
        }
    }

    /// The state file's new content with trust for `root` merged in, or the
    /// pointer of a setting a human put there that we will not override.
    fn merge(&self, root: &Path) -> Result<Merged> {
        let root_key = root
            .to_str()
            .context("trust root is not valid UTF-8")?
            .to_string();
        match self.harness {
            Harness::Claude => Ok(Merged::Content(claude_merge(&self.state, &root_key)?)),
            Harness::Codex => codex_merge(&self.state, &root_key),
        }
    }
}

/// The shared safety half: refuse anything that is not a specific directory
/// aciddog is entitled to speak for.
fn safe_to_trust(root: &Path, home: &Path) -> Result<(), String> {
    if root.parent().is_none() {
        return Err(
            "session cwd resolved to '/' — the session was spawned without a working directory"
                .to_string(),
        );
    }
    if home.starts_with(root) {
        return Err(format!(
            "'{}' is the home directory or an ancestor of it",
            root.display()
        ));
    }
    if root.to_str().is_none() {
        return Err(format!("'{}' is not valid UTF-8", root.display()));
    }
    Ok(())
}

/// The nearest ancestor of `cwd` (inclusive) that holds a `workspace.wcl`.
fn workspace_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join(WORKSPACE_MARKER).is_file())
        .map(Path::to_path_buf)
}

/// The nearest ancestor of `cwd` (inclusive) that holds a `.git` entry — the
/// git repository root, which is the widest path codex honours. A `git
/// worktree` checkout's `.git` is a *file*, not a directory, so this tests for
/// existence rather than for a directory.
fn git_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Parse claude's state file. A missing or blank file is an empty state, not
/// an error — claude creates it on first run.
fn read_state(path: &Path) -> Result<serde_json::Value> {
    let Some(text) = read_text(path)? else {
        return Ok(serde_json::Value::Object(serde_json::Map::new()));
    };
    if text.trim().is_empty() {
        return Ok(serde_json::Value::Object(serde_json::Map::new()));
    }
    let state: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("{} is not valid JSON", path.display()))?;
    anyhow::ensure!(state.is_object(), "{} is not a JSON object", path.display());
    Ok(state)
}

/// The first of `cwd` or its ancestors already recorded as trusted — claude
/// inherits trust down the tree, so any hit means no gate will fire.
fn trusted_ancestor(state: &serde_json::Value, cwd: &Path) -> Option<PathBuf> {
    let projects = state.get(PROJECTS)?.as_object()?;
    for dir in cwd.ancestors() {
        let entry = dir.to_str().and_then(|key| projects.get(key));
        if entry.and_then(|entry| entry.get(TRUST_KEY)) == Some(&serde_json::Value::Bool(true)) {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// Claude's state file with `hasTrustDialogAccepted` set for `root_key`. Every
/// other key (onboarding, oauth identity, per-project history) is carried
/// through untouched, and the result is pretty-printed to match how claude
/// writes the file itself.
fn claude_merge(state_path: &Path, root_key: &str) -> Result<Vec<u8>> {
    let mut state = read_state(state_path)?;
    let object = state
        .as_object_mut()
        .expect("read_state enforces an object");
    let projects = object
        .entry(PROJECTS)
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    anyhow::ensure!(
        projects.is_object(),
        "{}: `{PROJECTS}` is not a JSON object",
        state_path.display()
    );
    let entry = projects
        .as_object_mut()
        .expect("checked above")
        .entry(root_key.to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    anyhow::ensure!(
        entry.is_object(),
        "{}: the entry for {root_key} is not a JSON object",
        state_path.display(),
    );
    entry[TRUST_KEY] = serde_json::Value::Bool(true);

    let mut bytes = serde_json::to_vec_pretty(&state).context("failed to serialize trust state")?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Codex's `config.toml` with `[projects."<root_key>"] trust_level =
/// "trusted"` merged in.
///
/// The merge goes through `aciddog-merge`, which edits the TOML document in
/// place: comments, formatting and every unrelated key survive, and a path key
/// containing `.` (every `.tree/…` path does) lands as one quoted key rather
/// than as dotted-key nesting.
///
/// `previous` is empty and `force` is false, so a `trust_level` we did not
/// write — a human's own `"untrusted"`, say — comes back as a conflict and the
/// file is left exactly as it was.
fn codex_merge(state_path: &Path, root_key: &str) -> Result<Merged> {
    let current = match read_text(state_path)? {
        Some(text) => Some(prune_dead_worktrees(state_path, &text, root_key)?),
        None => None,
    };
    let fragment = json!({PROJECTS: {root_key: {CODEX_TRUST_KEY: CODEX_TRUSTED}}});
    let outcome = merge_settings(Fmt::Toml, current.as_deref(), &fragment, &[], false)
        .with_context(|| format!("failed to merge trust into {}", state_path.display()))?;
    match outcome.conflicts.first() {
        Some(pointer) => Ok(Merged::Conflict(pointer.clone())),
        None => Ok(Merged::Content(outcome.content.into_bytes())),
    }
}

/// Drop the `[projects."…"]` blocks that can only be aciddog's own dead
/// worktree entries, so codex's per-path trust table does not grow by one
/// block per ticket forever (see the module doc).
///
/// Runs only while we are rewriting the file anyway, and only over blocks
/// that satisfy all three of: strictly under the same aciddog workspace root
/// as this session, gone from disk, and carrying `trust_level = "trusted"` and
/// nothing else. Together those mean the block cannot be a human's — a human's
/// own entry is either outside the workspace, still on disk, or carries more
/// than the one key we write.
fn prune_dead_worktrees(state_path: &Path, current: &str, root_key: &str) -> Result<String> {
    // Without a workspace root there is no way to tell our entries from
    // anyone else's, so nothing is touched.
    let Some(workspace) = workspace_root(Path::new(root_key)) else {
        return Ok(current.to_string());
    };
    let projects = parse_to_value(Fmt::Toml, current)
        .with_context(|| format!("{} is not valid TOML", state_path.display()))?
        .get(PROJECTS)
        .cloned()
        .unwrap_or_else(|| json!({}));
    let dead = dead_worktree_keys(&projects, &workspace, root_key);
    if dead.is_empty() {
        return Ok(current.to_string());
    }
    let written: Vec<Written> = dead
        .iter()
        .map(|key| Written {
            pointer: json_pointer(&[PROJECTS, key, CODEX_TRUST_KEY]),
            kind: WrittenKind::Replace {
                value: json!(CODEX_TRUSTED),
            },
        })
        .collect();
    let outcome = remove_settings(Fmt::Toml, Some(current), &written, false)
        .with_context(|| format!("failed to prune dead entries from {}", state_path.display()))?;
    // The None arm is unreachable — `remove_settings` only returns it for an
    // absent file — and must never be allowed to stand in for empty content.
    Ok(outcome.map_or_else(|| current.to_string(), |outcome| outcome.content))
}

/// The `[projects]` keys that are dead aciddog worktrees, per
/// [`prune_dead_worktrees`]'s three conditions. `root_key` is this session's
/// own root, which is never a candidate however the disk looks.
fn dead_worktree_keys(
    projects: &serde_json::Value,
    workspace: &Path,
    root_key: &str,
) -> Vec<String> {
    let Some(entries) = projects.as_object() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|(key, entry)| {
            let path = Path::new(key.as_str());
            key.as_str() != root_key
                && path.is_absolute()
                && path.starts_with(workspace)
                && path != workspace
                && !path.exists()
                && entry.as_object().is_some_and(|entry| {
                    entry.len() == 1 && entry.get(CODEX_TRUST_KEY) == Some(&json!(CODEX_TRUSTED))
                })
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// A JSON pointer over literal key segments, escaped the way `aciddog-merge`
/// escapes them (path keys are full of `/`).
fn json_pointer(segments: &[&str]) -> String {
    segments.iter().fold(String::new(), |mut pointer, segment| {
        pointer.push('/');
        pointer.push_str(&segment.replace('~', "~0").replace('/', "~1"));
        pointer
    })
}

/// Codex's `[projects]` table as JSON, so the trust lookup is a plain map
/// read. A missing file is an empty table, not an error.
fn codex_projects(state_path: &Path) -> Result<serde_json::Value> {
    let Some(text) = read_text(state_path)? else {
        return Ok(json!({}));
    };
    Ok(parse_to_value(Fmt::Toml, &text)
        .with_context(|| format!("{} is not valid TOML", state_path.display()))?
        .get(PROJECTS)
        .cloned()
        .unwrap_or_else(|| json!({})))
}

fn codex_trusted(projects: &serde_json::Value, dir: &Path) -> bool {
    dir.to_str().is_some_and(|key| {
        projects
            .get(key)
            .and_then(|entry| entry.get(CODEX_TRUST_KEY))
            == Some(&json!(CODEX_TRUSTED))
    })
}

/// A state file's content, or None when it does not exist yet — both harnesses
/// create theirs on first run.
fn read_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// A merged state file, or the reason we declined to write one.
enum Merged {
    Content(Vec<u8>),
    /// A trust setting aciddog did not write is already at this JSON pointer.
    Conflict(String),
}

/// What [`write_trust`] did.
enum Publish {
    Wrote,
    /// A sibling session got there first, with this path.
    AlreadyTrusted(PathBuf),
    Conflict(String),
}

/// Merge the trust entry for `root` into the harness's state file.
/// Read-modify-write under an exclusive lock, published by temp-file + rename
/// so a reader never sees a half file and a crash cannot truncate the real one.
///
/// The rename is also what keeps an isolated session out of the human's
/// config: `aciddog-subman` symlinks `$CODEX_HOME/config.toml` at
/// `~/.codex/config.toml`, and replacing the *symlink* with a session-local
/// regular file leaves the human's copy byte-identical. Resolving the link and
/// writing through it would not.
fn write_trust(gate: &Gate, root: &Path, cwd: &Path, lock_dir: &Path) -> Result<Publish> {
    let _lock = lock(lock_dir)?;
    // Re-read under the lock: a sibling session may have seeded meanwhile.
    if let Some(trusted) = gate.already_trusted(root, cwd)? {
        return Ok(Publish::AlreadyTrusted(trusted));
    }
    match gate.merge(root)? {
        Merged::Conflict(pointer) => Ok(Publish::Conflict(pointer)),
        Merged::Content(bytes) => {
            write_atomic(&gate.state, &bytes)?;
            Ok(Publish::Wrote)
        }
    }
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
        /// marker in place and the worktree's own `.git` *file* — the real
        /// shape a ticket agent lands in (`git worktree add` writes a file
        /// there, not a directory, and codex's root resolution has to cope).
        fn worktree(&self, ws: &str, repo: &str, ticket: &str) -> PathBuf {
            let root = self.home.join("workspaces").join(ws);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(WORKSPACE_MARKER), "// workspace\n").unwrap();
            let tree = root.join(repo).join(".tree").join(ticket);
            std::fs::create_dir_all(&tree).unwrap();
            std::fs::write(tree.join(".git"), "gitdir: /elsewhere\n").unwrap();
            tree
        }

        fn seed(&self, cwd: &Path, config_dir: Option<&Path>) -> Outcome {
            seed_at("claude", cwd, &self.home, config_dir, &self.lock_dir)
        }

        fn seed_codex(&self, cwd: &Path, config_dir: Option<&Path>) -> Outcome {
            seed_at("codex", cwd, &self.home, config_dir, &self.lock_dir)
        }

        fn state(&self, config_dir: Option<&Path>) -> serde_json::Value {
            let path = config_dir
                .map(|dir| dir.join(".claude.json"))
                .unwrap_or_else(|| self.home.join(".claude.json"));
            read_state(&path).unwrap()
        }

        /// Where codex reads its config from, given the session's config dir.
        fn codex_path(&self, config_dir: Option<&Path>) -> PathBuf {
            config_dir
                .map(|dir| dir.join("config.toml"))
                .unwrap_or_else(|| self.home.join(".codex/config.toml"))
        }

        fn codex_text(&self, config_dir: Option<&Path>) -> String {
            std::fs::read_to_string(self.codex_path(config_dir)).unwrap_or_default()
        }

        fn write_codex(&self, config_dir: Option<&Path>, content: &str) -> PathBuf {
            let path = self.codex_path(config_dir);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    fn trusted(state: &serde_json::Value, path: &Path) -> bool {
        state[PROJECTS][path.to_str().unwrap()][TRUST_KEY] == json!(true)
    }

    /// Does codex's config trust exactly `path`? Read back through the TOML
    /// parser, so the assertion covers the emitted shape and not just a
    /// substring.
    fn codex_trusts(text: &str, path: &Path) -> bool {
        let value = parse_to_value(Fmt::Toml, text).expect("valid TOML");
        codex_trusted(&value[PROJECTS], path)
    }

    /// The `[projects]` keys in codex's config, sorted.
    fn codex_keys(text: &str) -> Vec<String> {
        let value = parse_to_value(Fmt::Toml, text).expect("valid TOML");
        let mut keys: Vec<String> = value[PROJECTS]
            .as_object()
            .map(|projects| projects.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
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
        // Only claude and codex have a gate the runner knows how to
        // pre-answer; the rest are unmeasured and must not be guessed at.
        for harness in ["copilot", "pi", "omp"] {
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

        let gate = Gate::for_harness("claude", &fx.home, None).unwrap();
        assert_eq!(
            gate.trust_root(&inner.join("deep"), &fx.home).unwrap(),
            inner
        );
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

    // ---- codex ----------------------------------------------------------
    //
    // Codex's gate is the same class of problem with one crucial difference:
    // trust is **not** inherited by descendants (measured — t-13131a2bec0e's
    // spec §2.3), so the entry has to name the worktree itself and the
    // already-trusted check has to be exact.

    #[test]
    fn codex_seeds_a_fresh_config_file_with_the_worktree_itself() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");

        assert_eq!(fx.seed_codex(&cwd, None), Outcome::Seeded(cwd.clone()));
        let text = fx.codex_text(None);
        assert!(codex_trusts(&text, &cwd), "{text}");
        // Not the workspace root: seeding an ancestor would be a silent no-op.
        assert_eq!(codex_keys(&text), vec![cwd.to_str().unwrap().to_string()]);
    }

    #[test]
    fn codex_emits_a_dotted_path_as_one_quoted_key() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");

        assert!(matches!(fx.seed_codex(&cwd, None), Outcome::Seeded(_)));
        // Every `.tree/…` path carries a `.`; emitted as dotted keys it would
        // nest tables per path segment and codex would never see the entry.
        let text = fx.codex_text(None);
        assert!(
            text.contains(&format!("[projects.\"{}\"]", cwd.display())),
            "{text}"
        );
        assert!(text.contains("trust_level = \"trusted\""), "{text}");
    }

    #[test]
    fn codex_keeps_comments_and_unrelated_keys() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        fx.write_codex(
            None,
            "# the human's own note\nmodel = \"gpt-5\"\n\n\
             [projects.\"/elsewhere\"]\ntrust_level = \"trusted\" # inline note\n\n\
             [tui]\ntheme = \"dark\"\n",
        );

        assert!(matches!(fx.seed_codex(&cwd, None), Outcome::Seeded(_)));
        let text = fx.codex_text(None);
        assert!(text.contains("# the human's own note"), "{text}");
        assert!(text.contains("# inline note"), "{text}");
        assert!(text.contains("model = \"gpt-5\""), "{text}");
        assert!(text.contains("theme = \"dark\""), "{text}");
        assert!(codex_trusts(&text, &cwd), "{text}");
        assert!(codex_trusts(&text, Path::new("/elsewhere")), "{text}");
    }

    #[test]
    fn codex_leaves_an_already_trusted_path_alone() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let original = format!(
            "# keep me\n[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
            cwd.display()
        );
        let path = fx.write_codex(None, &original);

        assert_eq!(
            fx.seed_codex(&cwd, None),
            Outcome::AlreadyTrusted(cwd.clone())
        );
        // Byte-identical: no rewrite at all.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn codex_does_not_treat_a_trusted_ancestor_as_trusted() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        // The regression guard for the one place claude's design does not
        // transfer: codex gates in `dirB/sub` even with `dirB` trusted, so a
        // trusted ancestor must neither short-circuit the seed nor stand in
        // for the worktree's own entry.
        let root = fx.home.join("workspaces/aciddog");
        fx.write_codex(
            None,
            &format!(
                "[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                root.display()
            ),
        );

        assert_eq!(fx.seed_codex(&cwd, None), Outcome::Seeded(cwd.clone()));
        let text = fx.codex_text(None);
        assert!(codex_trusts(&text, &cwd), "{text}");
        assert_eq!(codex_keys(&text).len(), 2, "{text}");
    }

    #[test]
    fn codex_seeds_the_git_root_when_the_cwd_is_below_it() {
        let fx = fixture();
        // What codex honours besides the cwd is the git repository root
        // containing it — a checkout whose cwd is a package subdirectory
        // gets one entry for the root, which does cover the subdirectory.
        let repo = fx.home.join("workspaces/aciddog/repo");
        let cwd = repo.join("pkg/deep");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        assert_eq!(fx.seed_codex(&cwd, None), Outcome::Seeded(repo.clone()));
        assert!(codex_trusts(&fx.codex_text(None), &repo));
    }

    #[test]
    fn codex_falls_back_to_the_cwd_when_the_git_root_is_refused() {
        let fx = fixture();
        // A box whose `$HOME` is a dotfiles checkout: `git_root` walks up to
        // `$HOME`, which is refused. Refusing outright would leave every
        // codex session on this box gated, so the narrower cwd wins.
        std::fs::create_dir_all(fx.home.join(".git")).unwrap();
        let cwd = fx.home.join("scratch/project");
        std::fs::create_dir_all(&cwd).unwrap();

        assert_eq!(fx.seed_codex(&cwd, None), Outcome::Seeded(cwd.clone()));
        assert!(codex_trusts(&fx.codex_text(None), &cwd));
    }

    #[test]
    fn codex_refuses_the_same_paths_claude_does() {
        let fx = fixture();
        assert!(matches!(
            fx.seed_codex(Path::new("/"), None),
            Outcome::Refused(reason) if reason.contains("'/'")
        ));
        assert!(matches!(
            fx.seed_codex(&fx.home.clone(), None),
            Outcome::Refused(_)
        ));
        assert!(matches!(
            fx.seed_codex(fx.home.parent().unwrap(), None),
            Outcome::Refused(_)
        ));
        assert!(matches!(
            fx.seed_codex(Path::new("relative/path"), None),
            Outcome::Refused(_)
        ));
        // Refusing means writing nothing at all.
        assert!(!fx.codex_path(None).exists());
    }

    #[test]
    fn codex_seeds_an_isolated_home_and_leaves_the_human_config_untouched() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        // What `creds::materialize` hands a subman-backed codex session.
        let config_dir = fx.home.join("iso/codex/.codex");
        fx.write_codex(Some(&config_dir), "model = \"gpt-5\"\n");

        assert_eq!(
            fx.seed_codex(&cwd, Some(&config_dir)),
            Outcome::Seeded(cwd.clone())
        );
        let text = fx.codex_text(Some(&config_dir));
        assert!(codex_trusts(&text, &cwd), "{text}");
        assert!(text.contains("model = \"gpt-5\""), "{text}");
        // Acceptance: the human's own config is not written by a spawn.
        assert!(!fx.codex_path(None).exists());
    }

    #[test]
    fn codex_detaches_a_symlinked_config_instead_of_writing_the_human_file() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        // `aciddog-subman` symlinks every top-level entry of `~/.codex` into
        // the session's config dir, and unlike claude's `.claude.json` there
        // is no exclusion for `config.toml` — so the session path normally
        // *is* the human's file. The temp-file + rename publish replaces the
        // symlink with a session-local regular file, which is the point.
        let human = fx.write_codex(None, "# the human's own config\nmodel = \"gpt-5\"\n");
        let original = std::fs::read_to_string(&human).unwrap();
        let config_dir = fx.home.join("iso/codex/.codex");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::os::unix::fs::symlink(&human, config_dir.join("config.toml")).unwrap();

        assert_eq!(
            fx.seed_codex(&cwd, Some(&config_dir)),
            Outcome::Seeded(cwd.clone())
        );
        // The human's file is byte-identical...
        assert_eq!(std::fs::read_to_string(&human).unwrap(), original);
        // ...and the session's copy is a regular file carrying both.
        let session = config_dir.join("config.toml");
        assert!(!std::fs::symlink_metadata(&session).unwrap().is_symlink());
        let text = std::fs::read_to_string(&session).unwrap();
        assert!(text.contains("# the human's own config"), "{text}");
        assert!(codex_trusts(&text, &cwd), "{text}");
    }

    #[test]
    fn codex_never_overrides_a_trust_level_a_human_wrote() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        // Codex persists nothing when the gate is answered "No, quit", so
        // this can only be hand-written — and it is not ours to reverse.
        let original = format!(
            "[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
            cwd.display()
        );
        let path = fx.write_codex(None, &original);

        assert!(matches!(
            fx.seed_codex(&cwd, None),
            Outcome::Refused(reason) if reason.contains("did not write")
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn codex_fails_without_clobbering_a_corrupt_config() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        let path = fx.write_codex(None, "[projects\nnot toml");

        assert!(matches!(fx.seed_codex(&cwd, None), Outcome::Failed(_)));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[projects\nnot toml"
        );
    }

    #[test]
    fn codex_gives_every_sibling_worktree_its_own_entry() {
        let fx = fixture();
        let first = fx.worktree("aciddog", "aciddog", "t-one");
        let second = fx.worktree("aciddog", "aciddog", "t-two");

        assert_eq!(fx.seed_codex(&first, None), Outcome::Seeded(first.clone()));
        assert_eq!(
            fx.seed_codex(&first, None),
            Outcome::AlreadyTrusted(first.clone()),
            "seeding is idempotent"
        );
        assert_eq!(
            fx.seed_codex(&second, None),
            Outcome::Seeded(second.clone())
        );

        // The opposite of claude's economics, and deliberately asserted:
        // without inheritance every worktree needs its own entry.
        let text = fx.codex_text(None);
        let mut expected = vec![
            first.to_str().unwrap().to_string(),
            second.to_str().unwrap().to_string(),
        ];
        expected.sort();
        assert_eq!(codex_keys(&text), expected, "{text}");
    }

    #[test]
    fn codex_prunes_only_its_own_dead_worktree_entries() {
        let fx = fixture();
        let live = fx.worktree("aciddog", "aciddog", "t-live");
        let workspace = fx.home.join("workspaces/aciddog");
        let dead = workspace.join("aciddog/.tree/t-merged");
        let dead_with_history = workspace.join("aciddog/.tree/t-annotated");
        let outside = fx.home.join("elsewhere/gone");
        fx.write_codex(
            None,
            &format!(
                "# keep me\n\
                 [projects.\"{live}\"]\ntrust_level = \"trusted\"\n\
                 [projects.\"{dead}\"]\ntrust_level = \"trusted\"\n\
                 [projects.\"{dead_with_history}\"]\n\
                 trust_level = \"trusted\"\napproved_commands = [\"ls\"]\n\
                 [projects.\"{outside}\"]\ntrust_level = \"trusted\"\n\
                 [projects.\"{workspace}\"]\ntrust_level = \"trusted\"\n",
                live = live.display(),
                dead = dead.display(),
                dead_with_history = dead_with_history.display(),
                outside = outside.display(),
                workspace = workspace.display(),
            ),
        );
        let fresh = fx.worktree("aciddog", "aciddog", "t-new");

        assert_eq!(fx.seed_codex(&fresh, None), Outcome::Seeded(fresh.clone()));

        let text = fx.codex_text(None);
        let mut expected = vec![
            live.to_str().unwrap().to_string(),
            // Carries a key we never write, so it is not ours to remove...
            dead_with_history.to_str().unwrap().to_string(),
            // ...as is anything outside the workspace...
            outside.to_str().unwrap().to_string(),
            // ...and the workspace root itself is not "strictly under" it.
            workspace.to_str().unwrap().to_string(),
            fresh.to_str().unwrap().to_string(),
        ];
        expected.sort();
        assert_eq!(codex_keys(&text), expected, "{text}");
        assert!(text.contains("# keep me"), "{text}");
        assert!(text.contains("approved_commands"), "{text}");
    }

    #[test]
    fn a_codex_config_outside_any_workspace_is_never_pruned() {
        let fx = fixture();
        // No `workspace.wcl` above the cwd means no way to tell our entries
        // from a human's, so nothing is dropped however dead it looks.
        let cwd = fx.home.join("scratch/project");
        std::fs::create_dir_all(&cwd).unwrap();
        let gone = fx.home.join("scratch/deleted");
        fx.write_codex(
            None,
            &format!(
                "[projects.\"{}\"]\ntrust_level = \"trusted\"\n",
                gone.display()
            ),
        );

        assert_eq!(fx.seed_codex(&cwd, None), Outcome::Seeded(cwd.clone()));
        assert_eq!(codex_keys(&fx.codex_text(None)).len(), 2);
    }

    #[test]
    fn the_codex_config_is_written_privately() {
        use std::os::unix::fs::PermissionsExt;

        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");
        assert!(matches!(fx.seed_codex(&cwd, None), Outcome::Seeded(_)));
        let path = fx.codex_path(None);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind");
    }

    #[test]
    fn seeding_one_harness_leaves_the_others_state_alone() {
        let fx = fixture();
        let cwd = fx.worktree("aciddog", "aciddog", "t-abc");

        assert!(matches!(fx.seed(&cwd, None), Outcome::Seeded(_)));
        assert!(!fx.codex_path(None).exists());

        assert!(matches!(fx.seed_codex(&cwd, None), Outcome::Seeded(_)));
        // Claude still holds exactly its own one workspace-root entry.
        assert_eq!(
            fx.state(None)[PROJECTS].as_object().unwrap().len(),
            1,
            "the codex seed wrote into claude's state file"
        );
    }

    #[test]
    fn each_harness_reads_its_own_isolation_variable() {
        assert_eq!(config_dir_var("claude"), Some("CLAUDE_CONFIG_DIR"));
        assert_eq!(config_dir_var("codex"), Some("CODEX_HOME"));
        assert_eq!(config_dir_var("pi"), None);
    }

    #[test]
    fn a_json_pointer_escapes_path_separators() {
        // `aciddog-merge` splits pointers on `/`, so a path key has to arrive
        // escaped or the removal would address five phantom segments.
        assert_eq!(
            json_pointer(&[PROJECTS, "/home/u/ws", CODEX_TRUST_KEY]),
            "/projects/~1home~1u~1ws/trust_level"
        );
        assert_eq!(json_pointer(&["a~b"]), "/a~0b");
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
