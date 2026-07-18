//! Hugging Face hub client: model search, file listing and download URLs.
//! Base URL comes from `ACIDDOG_MODEL_HF_BASE` (tests point it at a stub);
//! an optional `HF_TOKEN` env var authenticates gated repos.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;

/// Hub base URL (no trailing slash).
pub fn base() -> String {
    std::env::var("ACIDDOG_MODEL_HF_BASE")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://huggingface.co".into())
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("aciddog-model/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// Attach the optional HF token (gated models).
pub fn with_token(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match std::env::var("HF_TOKEN") {
        Ok(token) if !token.trim().is_empty() => req.bearer_auth(token.trim()),
        _ => req,
    }
}

/// A HF repo id (`org/name` or bare `name`): conservative path safety.
pub fn valid_repo(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 256
        && !repo.starts_with('/')
        && !repo.ends_with('/')
        && !repo.contains(' ')
        && !repo
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
        && repo.chars().all(|c| !c.is_control() && c != '\\')
}

/// A file path inside a HF repo (relative, no traversal).
pub fn valid_file(path: &str) -> bool {
    valid_repo(path) && path.len() <= 512
}

/// Download URL of one file at the main revision.
pub fn resolve_url(repo: &str, file: &str) -> String {
    format!("{}/{repo}/resolve/main/{file}", base())
}

#[derive(Debug, Clone, Serialize)]
pub struct HfFile {
    pub path: String,
    pub size: u64,
}

/// List a repo's files (`GET /api/models/<repo>?blobs=true`).
pub async fn files(repo: &str) -> Result<Vec<HfFile>> {
    if !valid_repo(repo) {
        bail!("invalid Hugging Face repo id {repo:?}")
    }
    let url = format!("{}/api/models/{repo}?blobs=true", base());
    let response = with_token(client()?.get(&url)).send().await?;
    if !response.status().is_success() {
        bail!(
            "Hugging Face model lookup failed ({}) for {repo}",
            response.status()
        )
    }
    let body: Value = response.json().await?;
    let siblings = body["siblings"]
        .as_array()
        .context("Hugging Face response has no siblings")?;
    let mut out = Vec::new();
    for sibling in siblings {
        let Some(path) = sibling["rfilename"].as_str() else {
            continue;
        };
        out.push(HfFile {
            path: path.to_string(),
            size: sibling["size"].as_u64().unwrap_or(0),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct HfModel {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
    pub updated_at: Option<String>,
}

/// Search the hub (`GET /api/models?search=…&sort=downloads`).
pub async fn search(q: &str, limit: u64) -> Result<Vec<HfModel>> {
    let url = format!("{}/api/models", base());
    let response = with_token(client()?.get(&url).query(&[
        ("search", q),
        ("limit", &limit.to_string()),
        ("sort", "downloads"),
    ]))
    .send()
    .await?;
    if !response.status().is_success() {
        bail!("Hugging Face search failed ({})", response.status())
    }
    let body: Value = response.json().await?;
    let entries = body
        .as_array()
        .context("Hugging Face search returned no list")?;
    let mut out = Vec::new();
    for entry in entries {
        let Some(id) = entry["id"].as_str().or_else(|| entry["modelId"].as_str()) else {
            continue;
        };
        out.push(HfModel {
            id: id.to_string(),
            downloads: entry["downloads"].as_u64().unwrap_or(0),
            likes: entry["likes"].as_u64().unwrap_or(0),
            updated_at: entry["lastModified"].as_str().map(str::to_owned),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_ids_validate() {
        assert!(valid_repo("Qwen/Qwen2.5-7B-Instruct-GGUF"));
        assert!(valid_repo("gpt2"));
        assert!(!valid_repo(""));
        assert!(!valid_repo("/leading"));
        assert!(!valid_repo("trailing/"));
        assert!(!valid_repo("a/../b"));
        assert!(!valid_repo("has space"));
        assert!(!valid_repo("a//b"));
    }

    #[test]
    fn file_paths_validate() {
        assert!(valid_file("model-00001-of-00002.gguf"));
        assert!(valid_file("sub/dir/file.bin"));
        assert!(!valid_file("../evil"));
        assert!(!valid_file("/etc/passwd"));
        assert!(!valid_file(""));
    }
}
