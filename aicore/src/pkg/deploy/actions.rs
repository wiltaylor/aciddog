use std::path::PathBuf;

use super::merge::Fmt;

/// Where a deploy lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Scope::User),
            "project" => Some(Scope::Project),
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
