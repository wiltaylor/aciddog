//! Helpers shared by every aciddog crate: XDG-style directory resolution
//! with per-crate env overrides, and WCL scalar extraction. Each crate keeps
//! its own `Dirs` struct (their layouts genuinely differ) — only the
//! resolution primitives live here.

pub mod dirs;
pub mod wcl;
