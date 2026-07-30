//! Package authoring drafts: one bridge-managed writable checkout per
//! configured package repo (under `cfg.pkg_drafts_dir`), independent of any
//! workspace. The UI works through typed repository/package/item operations;
//! this module resolves those onto backing files and targeted manifest edits,
//! scaffolds through the aciddog-pkg authoring CLI, and "push" publishes the checkout (lint +
//! version bump + tag + push via `package publish`) then fans the update out
//! to every deployed target.
//!
//! Draft file I/O deliberately does NOT ride `/api/fs/*`: `cfg.fs_root` may
//! exclude the drafts dir (it falls back to workspaces_dir when that lives
//! outside $HOME). The draft endpoints confine to the draft checkout itself.
//!
//! Git credentials come from the per-repo pkgcred assignments
//! (`pkgcred::env_for_all` — per-URL helpers via GIT_CONFIG_* env), the same
//! path every aciddog-pkg child uses; git ≥ 2.31 reads them for the bridge's
//! own git invocations too. They reach git as a `crate::git::Cred` built by
//! `repo::draft_cred`: this module names git *operations* and runs none of
//! its own, so the baseline, the timeout and the auth-failure classification
//! are the same ones the workspace repos get (#27). It used to keep a copy of
//! that baseline whose own comment conceded it "mirrors" the canonical one —
//! and a mirror cannot be classified, cannot disable helpers, and drifts.
//!
//! Locking: per-draft mutations serialize on `state.git_locks.repo(draft)`;
//! CLI steps additionally take `pkg_lock` (always draft-lock first), and
//! `pkg_lock` is NEVER held across `pkg_sync::sync_workspace` (it locks
//! internally — a tokio Mutex is not reentrant).

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;

use crate::pkg::PkgError;

mod items;
mod publish;
mod repo;
mod scaffold;
mod skills;

pub use items::{
    delete_handler, file_get_handler, file_write_handler, item_delete_handler, item_get_handler,
    item_save_handler, package_delete_handler, package_save_handler, tree_handler,
};
pub use publish::{
    github_owners_handler, github_repos_handler, push_handler, repo_connect_handler,
};
pub use repo::{ensure_handler, repos_handler, reset_handler};
pub use scaffold::{item_add_handler, package_new_handler};
pub use skills::{
    skill_file_get_handler, skill_file_save_handler, skill_folder_create_handler,
    skill_path_delete_handler, skill_tree_handler,
};

const FAST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Default)]
pub struct DraftStatus {
    pub cloned: bool,
    pub dirty: bool,
    pub ahead: u32,
    pub behind: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub url_mismatch: bool,
    pub path: String,
}

fn draft_dir(cfg: &crate::config::Config, repo: &str) -> PathBuf {
    // `repo` passed validate_name (kebab-case) — safe as a path segment.
    cfg.pkg_drafts_dir.join(repo)
}

pub const ITEM_KINDS: &[&str] = &["skill", "agent", "command", "hook", "settings"];
/// Keep in sync with aciddog-pkg's authoring::HOOK_EVENTS / model/load.rs.
pub const HOOK_EVENTS: &[&str] = &[
    "stop",
    "user_prompt",
    "pre_tool",
    "post_tool",
    "session_start",
    "notification",
];
/// Keep in sync with aciddog-pkg's authoring::SETTINGS_SCOPES.
pub const SETTINGS_SCOPES: &[&str] = &["any", "user", "project", "sub"];

fn err_text(e: &PkgError) -> String {
    match e {
        PkgError::InvalidInput(m) | PkgError::Timeout(m) | PkgError::Internal(m) => m.clone(),
        PkgError::NotInstalled(b) => format!("{b} is not installed"),
        PkgError::CliFailed { stderr, .. } => stderr.clone(),
        PkgError::Fs(e) => format!("{e:?}"),
    }
}
