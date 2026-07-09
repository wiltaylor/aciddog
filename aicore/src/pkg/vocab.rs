//! Embedded WCL vocabulary (schemas) for aicore's file formats, served as
//! system imports the loader appends to user sources — spans in user files
//! stay untouched because the source is an unchanged prefix.

use wcl_lang::{FileLoader, Registry, disk_loader};

pub const PACKAGE_VOCAB: &str = include_str!("vocab/package.wcl");
pub const REPO_VOCAB: &str = include_str!("vocab/repo.wcl");
pub const PROFILE_VOCAB: &str = include_str!("vocab/profile.wcl");
pub const LOCK_VOCAB: &str = include_str!("vocab/lock.wcl");
pub const REPOS_VOCAB: &str = include_str!("vocab/repos.wcl");

pub const PACKAGE_IMPORT: &str = "aicore/package.wcl";
pub const REPO_IMPORT: &str = "aicore/repo.wcl";
pub const PROFILE_IMPORT: &str = "aicore/profile.wcl";
pub const LOCK_IMPORT: &str = "aicore/lock.wcl";
pub const REPOS_IMPORT: &str = "aicore/repos.wcl";

pub fn loader() -> FileLoader {
    let mut reg = Registry::new();
    reg.register(PACKAGE_IMPORT, PACKAGE_VOCAB);
    reg.register(REPO_IMPORT, REPO_VOCAB);
    reg.register(PROFILE_IMPORT, PROFILE_VOCAB);
    reg.register(LOCK_IMPORT, LOCK_VOCAB);
    reg.register(REPOS_IMPORT, REPOS_VOCAB);
    reg.loader(disk_loader())
}

/// Append a system import to a user source without disturbing its spans.
pub fn with_import(source: &str, import: &str) -> String {
    let mut s = String::with_capacity(source.len() + 64);
    s.push_str(source);
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(&format!("import <{import}>\n"));
    s
}
