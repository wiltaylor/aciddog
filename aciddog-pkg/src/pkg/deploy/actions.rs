use std::path::PathBuf;

use super::merge::Fmt;

/// Where a deploy lands. `Sub` targets a per-(harness, subscription-account)
/// overlay dir that acts as a fake $HOME — adapters resolve paths exactly as
/// for `User`; `aciddog-subman materialize` composes the overlay into the
/// session config dir at spawn time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
    Sub,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Scope::User),
            "project" => Some(Scope::Project),
            "sub" => Some(Scope::Sub),
            _ => None,
        }
    }
}

/// One planned filesystem effect. Plans are pure; apply executes them.
#[derive(Debug, Clone)]
pub enum Action {
    CopyDir {
        src: PathBuf,
        dst: PathBuf,
    },
    CopyFile {
        src: PathBuf,
        dst: PathBuf,
    },
    /// Generated content (e.g. an MCP decl rendered for a polyfill).
    WriteFile {
        dst: PathBuf,
        contents: String,
    },
    MergeSettings {
        file: PathBuf,
        fmt: Fmt,
        fragment: serde_json::Value,
    },
}
