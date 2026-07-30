//! Helpers shared by every aciddog crate: XDG-style directory resolution
//! with per-crate env overrides, WCL scalar extraction, and the
//! `GIT_CONFIG_*` env guard every spawner applies before it hands a child to
//! git. Each crate keeps its own `Dirs` struct (their layouts genuinely
//! differ) — only the resolution primitives live here.

pub mod dirs;
pub mod gitconfig;
pub mod wcl;
