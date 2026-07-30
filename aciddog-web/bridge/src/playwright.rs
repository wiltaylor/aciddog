//! Settings: playwright CLI + browser manager (`/api/playwright/*`). Same
//! safety model as pkg.rs: user-supplied values hit allowlists / strict
//! regexes before they reach argv (never a shell); slow ops (npm install,
//! browser downloads) run as shared pkg jobs (`pkg::start_job`, polled via
//! `/api/playwright/job`) so no HTTP response outlives a fronting proxy;
//! mutations serialize on `pkg_lock` (they write the same ~/.local prefix
//! the harness installs use). Browsers live in `~/.cache/ms-playwright`
//! (inside the persistent home volume in the container).

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

const FAST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Browsers installable from the panel. The container image only bakes
/// runtime libraries for these — webkit is deliberately unsupported.
pub const PW_BROWSERS: &[&str] = &["chromium", "firefox"];

fn validate_browser(s: &str) -> Result<&str, PkgError> {
    if PW_BROWSERS.contains(&s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "unknown browser '{s}' (expected one of: {})",
            PW_BROWSERS.join(", ")
        )))
    }
}

/// Browser cache dir names: `<name>-<build>` where name is lowercase words
/// joined by `_` (e.g. `chromium_headless_shell-1148`). Structurally excludes
/// path separators, dots and leading dashes — the validated value is joined
/// directly under the browsers root for removal.
fn validate_browser_dir(s: &str) -> Result<&str, PkgError> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[a-z0-9]+(_[a-z0-9]+)*-[0-9]+$").unwrap());
    if s.len() <= 64 && re.is_match(s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "invalid browser dir '{s}' (expected <name>-<build>)"
        )))
    }
}

fn browsers_root() -> PathBuf {
    pkg::home_dir().join(".cache/ms-playwright")
}

/// The playwright binary bundled inside the global @playwright/cli install
/// (version-matched to the CLI's pinned playwright), else any standalone
/// `playwright` on PATH.
fn playwright_bin() -> Option<PathBuf> {
    let bundled = pkg::home_dir()
        .join(".local/lib/node_modules/@playwright/cli/node_modules/.bin/playwright");
    if bundled.is_file() {
        return Some(bundled);
    }
    pkg::find_binary("playwright")
}

/* ------------------------------ status scan ------------------------------- */

/// One `browsers` row: dir name split into browser name + build number.
fn browser_row(dir_name: &str, size_bytes: u64) -> Option<Value> {
    validate_browser_dir(dir_name).ok()?;
    let (name, build) = dir_name.rsplit_once('-')?;
    Some(json!({
        "name": name.replace('_', "-"),
        "dir": dir_name,
        "build": build,
        "size_bytes": size_bytes,
    }))
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| {
            let Ok(meta) = e.metadata() else { return 0 };
            if meta.is_dir() {
                dir_size(&e.path())
            } else {
                meta.len()
            }
        })
        .sum()
}

/// Scan the browsers root for `<name>-<build>` dirs (skips `.links` etc.).
fn scan_browsers(root: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut rows: Vec<Value> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            browser_row(&name, dir_size(&e.path()))
        })
        .collect();
    rows.sort_by(|a, b| a["dir"].as_str().cmp(&b["dir"].as_str()));
    rows
}

/// Version probes are node startups (slow); cache like HARNESSES_CACHE,
/// busted by CLI installs and `?refresh=true`.
static CLI_CACHE: std::sync::RwLock<Option<std::sync::Arc<Value>>> = std::sync::RwLock::new(None);

pub(crate) fn invalidate_cli_cache() {
    *CLI_CACHE.write().unwrap() = None;
}

async fn probe_version(bin: &Path) -> Option<String> {
    let out = pkg::run_bin_env(bin, &["--version"], None, FAST_TIMEOUT, &[], None)
        .await
        .ok()?;
    if !out.output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.output.stdout);
    let text = text.trim();
    Some(text.strip_prefix("Version ").unwrap_or(text).to_string())
}

async fn cli_status() -> Value {
    if let Some(v) = CLI_CACHE.read().unwrap().clone() {
        return (*v).clone();
    }
    let cli_bin = pkg::find_binary("playwright-cli");
    let cli_version = match &cli_bin {
        Some(bin) => probe_version(bin).await,
        None => None,
    };
    let pw_bin = playwright_bin();
    let pw_version = match &pw_bin {
        Some(bin) => probe_version(bin).await,
        None => None,
    };
    let v = json!({
        "cli": {
            "detected": cli_bin.is_some(),
            "version": cli_version,
            "binary": cli_bin.map(|p| p.display().to_string()),
        },
        "playwright": {
            "detected": pw_bin.is_some(),
            "version": pw_version,
        },
    });
    *CLI_CACHE.write().unwrap() = Some(std::sync::Arc::new(v.clone()));
    v
}

/* -------------------------------- handlers -------------------------------- */

#[derive(Deserialize)]
pub struct StatusQ {
    #[serde(default)]
    refresh: bool,
}

/// GET /api/playwright/status[?refresh=true] — CLI/playwright versions
/// (cached) + installed browsers (fresh dir scan with sizes).
pub async fn status_handler(
    _auth: AuthUser,
    Query(q): Query<StatusQ>,
) -> Result<Json<Value>, ApiError> {
    if q.refresh {
        invalidate_cli_cache();
    }
    let mut v = cli_status().await;
    let root = browsers_root();
    let root2 = root.clone();
    let browsers = tokio::task::spawn_blocking(move || scan_browsers(&root2))
        .await
        .map_err(|e| ApiError::internal(format!("browser scan: {e}")))?;
    v["browsers_root"] = json!(root.display().to_string());
    v["browsers"] = json!(browsers);
    Ok(Json(v))
}

/// POST /api/playwright/cli/install — install/update @playwright/cli into
/// ~/.local via npm, as a background job.
pub async fn cli_install_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let state2 = state.clone();
    let id = pkg::start_job(
        "playwright",
        "cli-install",
        vec!["@playwright/cli".into()],
        async move {
            let _lock = state2.pkg_lock.lock().await;
            let npm =
                pkg::find_binary("npm").ok_or_else(|| PkgError::NotInstalled("npm".into()))?;
            // Belt and braces over ~/.npmrc: the bridge-spawned npm must
            // never try the read-only system prefix.
            let env = vec![(
                "NPM_CONFIG_PREFIX".to_string(),
                pkg::home_dir().join(".local").display().to_string(),
            )];
            let out = pkg::run_bin_env(
                &npm,
                &["install", "-g", "@playwright/cli@latest"],
                None,
                pkg::slow(&state2.cfg),
                &env,
                None,
            )
            .await?;
            invalidate_cli_cache();
            pkg::text_result(out)
        },
    )?;
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
pub struct BrowserBody {
    browser: String,
}

/// POST /api/playwright/browser/install {browser} — download/refresh one
/// browser build as a background job (downloads run 100-400MB; the job
/// timeout is HERDR_WEB_PKG_TIMEOUT_SECS, default 300s).
pub async fn browser_install_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<BrowserBody>,
) -> Result<Json<Value>, ApiError> {
    let browser = validate_browser(&body.browser)?.to_string();
    let state2 = state.clone();
    let subject = browser.clone();
    let id = pkg::start_job("playwright", "browser-install", vec![subject], async move {
        let _lock = state2.pkg_lock.lock().await;
        let bin = playwright_bin().ok_or_else(|| {
            PkgError::NotInstalled("playwright (install the Playwright CLI first)".into())
        })?;
        let out = pkg::run_bin_env(
            &bin,
            &["install", &browser],
            None,
            pkg::slow(&state2.cfg),
            &[],
            None,
        )
        .await?;
        pkg::text_result(out)
    })?;
    Ok(Json(json!({ "job": id })))
}

#[derive(Deserialize)]
pub struct BrowserDirBody {
    dir: String,
}

/// POST /api/playwright/browser/remove {dir} — delete one browser build from
/// the cache (inline: local deletion is fast). Targets the exact dir so
/// stale builds left behind by CLI updates are removable too.
pub async fn browser_remove_handler(
    _auth: AuthUser,
    Json(body): Json<BrowserDirBody>,
) -> Result<Json<Value>, ApiError> {
    let dir = validate_browser_dir(&body.dir)?.to_string();
    let root = browsers_root();
    let target = root.join(&dir);
    // The regex excludes separators/dots, so the join can't escape the root —
    // assert it anyway.
    if target.parent() != Some(root.as_path()) || !target.is_dir() {
        return Err(ApiError::not_found(format!("no browser dir '{dir}'")));
    }
    let freed = tokio::task::spawn_blocking(move || {
        let size = dir_size(&target);
        std::fs::remove_dir_all(&target).map(|()| size)
    })
    .await
    .map_err(|e| ApiError::internal(format!("remove: {e}")))?
    .map_err(|e| ApiError::internal(format!("remove '{dir}': {e}")))?;
    Ok(Json(json!({ "removed": dir, "freed_bytes": freed })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_allowlist_is_strict() {
        assert!(validate_browser("chromium").is_ok());
        assert!(validate_browser("firefox").is_ok());
        assert!(validate_browser("webkit").is_err());
        assert!(validate_browser("-rf").is_err());
        assert!(validate_browser("").is_err());
    }

    #[test]
    fn browser_dir_names_are_structural() {
        assert!(validate_browser_dir("chromium-1148").is_ok());
        assert!(validate_browser_dir("chromium_headless_shell-1148").is_ok());
        assert!(validate_browser_dir("ffmpeg-1010").is_ok());
        assert!(validate_browser_dir("chromium").is_err()); // no build
        assert!(validate_browser_dir("Chromium-1").is_err()); // case
        assert!(validate_browser_dir("../x-1").is_err());
        assert!(validate_browser_dir("a/b-1").is_err());
        assert!(validate_browser_dir("-rf-1").is_err());
        assert!(validate_browser_dir(".links-1").is_err());
    }

    #[test]
    fn scan_parses_names_builds_and_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["chromium-1148", "chromium_headless_shell-1148", ".links"] {
            std::fs::create_dir(tmp.path().join(d)).unwrap();
        }
        std::fs::write(tmp.path().join("chromium-1148/chrome"), vec![0u8; 1024]).unwrap();
        std::fs::write(tmp.path().join("not-a-browser"), b"file").unwrap();
        let rows = scan_browsers(tmp.path());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "chromium");
        assert_eq!(rows[0]["build"], "1148");
        assert_eq!(rows[0]["size_bytes"], 1024);
        assert_eq!(rows[1]["name"], "chromium-headless-shell");
    }
}
