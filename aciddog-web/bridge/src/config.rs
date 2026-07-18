//! Startup configuration, read entirely from the environment.
//!
//! The bridge hosts the PTY sessions and is the security boundary in front of
//! them, so the credential + JWT settings live here and are validated at boot.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use wcl_lang::{Document, Value};

pub struct Config {
    /// `host:port` the HTTP server binds to. Localhost only by default.
    pub addr: String,
    /// Shell spawned in terminal panes.
    pub shell: String,
    /// Per-pane output ring buffer replayed to (re)connecting clients.
    pub scrollback_bytes: usize,
    /// Home directory: default pane cwd and the base for `~/.webui`.
    pub home: PathBuf,
    /// HS256 secret used to validate forge-issued JWTs. `None` = auth disabled
    /// (open mode), matching forge-server's own auth-disabled behaviour.
    pub jwt_secret: Option<String>,
    /// Lifetime of an issued token, in seconds — the `Max-Age` of the preview
    /// cookie the bridge sets alongside forge's login.
    pub token_ttl_secs: u64,
    /// Whether the noVNC desktop view is available (set in the demo container).
    pub feature_desktop: bool,
    /// Whether the web preview browser is available.
    pub feature_preview: bool,
    /// Initial URL shown in the preview browser.
    pub preview_default_url: String,
    /// Local unix socket agents use (via the `webui` CLI) to drive the web UI.
    pub agent_socket: PathBuf,
    /// Directory pasted images are written to before being handed to a pane.
    pub pastes_dir: PathBuf,
    /// Root the fs/git endpoints are confined to (canonicalised).
    pub fs_root: PathBuf,
    /// File the cloudflared launcher writes the public tunnel URL to (absent
    /// or empty when no tunnel is running).
    pub tunnel_url_file: PathBuf,
    /// Timeout for slow aciddog-pkg operations (harness installs, git clones).
    pub pkg_timeout_secs: u64,
    /// aciddog-pkg binary override for dev (`HERDR_WEB_PKG_BIN`); default is a
    /// PATH lookup.
    pub pkg_bin: Option<PathBuf>,
    /// Program spawned for agent panes (`HERDR_WEB_ACIDDOG_RUN_BIN`, default
    /// `aciddog-run` from PATH).
    pub aciddog_run_bin: String,
    /// CLI exposed to column scripts (`HERDR_WEB_ACIDDOG_TASK_BIN`, default
    /// `aciddog-task` discovered beside the bridge or from PATH).
    pub aciddog_task_bin: String,
    /// aciddog-subman binary override for dev (`HERDR_WEB_SUBMAN_BIN`);
    /// default is a locate/PATH lookup like the other helpers.
    pub subman_bin: Option<PathBuf>,
    /// The aciddog-task daemon socket (`HERDR_WEB_TASKD_SOCK` override; else
    /// the daemon's own conventions — see `taskman::socket_path`).
    pub taskd_sock: PathBuf,
    /// aciddog-memory daemon socket and administrator credential.
    pub memory_sock: PathBuf,
    pub memory_admin_token: PathBuf,
    /// aciddog-remote-control local RPC socket, administrator token, and the
    /// loopback WebSocket listener used by the public reverse-connection proxy.
    pub remote_sock: PathBuf,
    pub remote_admin_token: PathBuf,
    pub remote_native_url: String,
    /// Per-arch static endpoint binaries served by the pairing-code-gated
    /// download route (`<dir>/{x86_64,aarch64}/aciddog-remote-control`).
    /// Override: HERDR_WEB_ENDPOINT_BIN_DIR.
    pub endpoint_bin_dir: PathBuf,
    /// aciddog-env (ephemeral environments) daemon socket and admin token.
    pub env_sock: PathBuf,
    pub env_admin_token: PathBuf,
    /// aciddog-model (local AI models) daemon socket and admin token.
    pub model_sock: PathBuf,
    pub model_admin_token: PathBuf,
    /// Parent directory containing filesystem-backed workspaces.
    pub workspaces_dir: PathBuf,
    /// Git credential store (0700 dir; secrets 0600). Override:
    /// HERDR_WEB_GITCRED_DIR (tests point it at a temp tree).
    pub gitcred_dir: PathBuf,
    /// Bridge-managed writable package-repo checkouts (authoring drafts),
    /// one per configured package repo. Override: HERDR_WEB_PKG_DRAFTS_DIR.
    pub pkg_drafts_dir: PathBuf,
    /// Persisted test-run history, one JSON file per workspace. Override:
    /// HERDR_WEB_TEST_RUNS_DIR.
    pub test_runs_dir: PathBuf,
    /// Persisted benchmark-run history, one JSON file per workspace.
    /// Override: HERDR_WEB_BENCHMARK_RUNS_DIR.
    pub benchmark_runs_dir: PathBuf,
}

impl Config {
    pub fn from_env() -> Result<Config> {
        // forge-server binds FORGE_HOST:FORGE_PORT; the bridge merges its routes
        // into forge's router and serves the combined app on the same address.
        let host = env_or("FORGE_HOST", "127.0.0.1");
        let port = env_or("FORGE_PORT", "8787");
        let addr = format!("{host}:{port}");

        let shell = match std::env::var("HERDR_WEB_SHELL") {
            Ok(v) if !v.trim().is_empty() => v,
            _ => std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into()),
        };

        let scrollback_bytes = env_or("HERDR_WEB_SCROLLBACK_BYTES", "262144")
            .parse()
            .context("HERDR_WEB_SCROLLBACK_BYTES must be a byte count")?;

        // Auth is forge's job: login (POST /api/auth/login) and JWT issuance are
        // forge-server's, keyed on FORGE_JWT_SECRET / FORGE_AUTH_USERS. The
        // bridge only *validates* those tokens on its own routes (terminal WS,
        // preview cookie), so it just needs the same secret. Unset = open mode.
        let jwt_secret = match std::env::var("FORGE_JWT_SECRET") {
            Ok(s) if !s.trim().is_empty() => {
                if s.len() < 32 {
                    return Err(anyhow!(
                        "FORGE_JWT_SECRET must be at least 32 characters (got {})",
                        s.len()
                    ));
                }
                Some(s)
            }
            _ => {
                tracing::warn!("FORGE_JWT_SECRET not set — auth is disabled (every route is open)");
                None
            }
        };

        let token_ttl_secs = env_or("FORGE_JWT_TTL_SECS", "86400")
            .parse()
            .context("FORGE_JWT_TTL_SECS must be a number of seconds")?;

        // Agent control channel + paste scratch dir, under ~/.webui by default.
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        let workspaces_dir = load_workspaces_dir(&home)?;
        let webui_dir = home.join(".webui");
        let agent_socket = crate::agentsock::agent_socket_path();
        let pastes_dir = webui_dir.join("pastes");

        // Confine the fs/git endpoints; canonicalise so the prefix check in
        // files.rs compares like with like (best-effort if the root is missing).
        let fs_root = match std::env::var("HERDR_WEB_FS_ROOT") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ if workspaces_dir.starts_with(&home) => home.clone(),
            _ => workspaces_dir.clone(),
        };
        let fs_root = std::fs::canonicalize(&fs_root).unwrap_or(fs_root);

        let gitcred_dir = match std::env::var("HERDR_WEB_GITCRED_DIR") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => match std::env::var("XDG_DATA_HOME") {
                Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
                _ => home.join(".local/share"),
            }
            .join("aciddog-web/git-credentials"),
        };

        let pkg_drafts_dir = match std::env::var("HERDR_WEB_PKG_DRAFTS_DIR") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => match std::env::var("XDG_DATA_HOME") {
                Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
                _ => home.join(".local/share"),
            }
            .join("aciddog-web/pkg-drafts"),
        };

        let test_runs_dir = match std::env::var("HERDR_WEB_TEST_RUNS_DIR") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => match std::env::var("XDG_DATA_HOME") {
                Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
                _ => home.join(".local/share"),
            }
            .join("aciddog-web/test-runs"),
        };

        let benchmark_runs_dir = match std::env::var("HERDR_WEB_BENCHMARK_RUNS_DIR") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => match std::env::var("XDG_DATA_HOME") {
                Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
                _ => home.join(".local/share"),
            }
            .join("aciddog-web/benchmark-runs"),
        };

        let tunnel_url_file = match std::env::var("HERDR_WEB_TUNNEL_URL_FILE") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => webui_dir.join("cloudflared").join("url"),
        };

        Ok(Config {
            addr,
            shell,
            scrollback_bytes,
            home: home.clone(),
            jwt_secret,
            token_ttl_secs,
            feature_desktop: env_bool("HERDR_WEB_DESKTOP"),
            feature_preview: env_bool("HERDR_WEB_PREVIEW"),
            preview_default_url: env_or("HERDR_WEB_PREVIEW_DEFAULT_URL", ""),
            agent_socket,
            pastes_dir,
            fs_root,
            tunnel_url_file,
            pkg_timeout_secs: env_or("HERDR_WEB_PKG_TIMEOUT_SECS", "300")
                .parse()
                .context("HERDR_WEB_PKG_TIMEOUT_SECS must be a number of seconds")?,
            pkg_bin: match std::env::var("HERDR_WEB_PKG_BIN") {
                Ok(p) if !p.trim().is_empty() => Some(PathBuf::from(p)),
                _ => locate_helper("aciddog-pkg"),
            },
            aciddog_run_bin: match std::env::var("HERDR_WEB_ACIDDOG_RUN_BIN") {
                Ok(p) if !p.trim().is_empty() => p,
                _ => locate_helper("aciddog-run")
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "aciddog-run".into()),
            },
            aciddog_task_bin: match std::env::var("HERDR_WEB_ACIDDOG_TASK_BIN") {
                Ok(p) if !p.trim().is_empty() => p,
                _ => locate_helper("aciddog-task")
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "aciddog-task".into()),
            },
            subman_bin: match std::env::var("HERDR_WEB_SUBMAN_BIN") {
                Ok(p) if !p.trim().is_empty() => Some(PathBuf::from(p)),
                _ => locate_helper("aciddog-subman"),
            },
            taskd_sock: crate::taskman::socket_path(),
            memory_sock: memory_socket_path(),
            memory_admin_token: match std::env::var("ACIDDOG_MEMORY_ADMIN_TOKEN_FILE") {
                Ok(path) if !path.trim().is_empty() => PathBuf::from(path),
                _ => std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("aciddog-memory/admin.token"),
            },
            remote_sock: remote_socket_path(),
            remote_admin_token: match std::env::var("ACIDDOG_REMOTE_ADMIN_TOKEN_FILE") {
                Ok(path) if !path.trim().is_empty() => PathBuf::from(path),
                _ => std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("aciddog-remote-control/admin.token"),
            },
            remote_native_url: env_or("ACIDDOG_REMOTE_NATIVE_URL", "ws://127.0.0.1:8791"),
            endpoint_bin_dir: PathBuf::from(env_or(
                "HERDR_WEB_ENDPOINT_BIN_DIR",
                "/usr/local/share/aciddog/endpoint",
            )),
            env_sock: env_socket_path(),
            env_admin_token: match std::env::var("ACIDDOG_ENV_ADMIN_TOKEN_FILE") {
                Ok(path) if !path.trim().is_empty() => PathBuf::from(path),
                _ => std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("aciddog-env/admin.token"),
            },
            model_sock: model_socket_path(),
            model_admin_token: match std::env::var("ACIDDOG_MODEL_ADMIN_TOKEN_FILE") {
                Ok(path) if !path.trim().is_empty() => PathBuf::from(path),
                _ => std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("aciddog-model/admin.token"),
            },
            workspaces_dir,
            gitcred_dir,
            pkg_drafts_dir,
            test_runs_dir,
            benchmark_runs_dir,
        })
    }
}

fn remote_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ACIDDOG_REMOTE_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("aciddog-remote-control/daemon.sock"),
        None => PathBuf::from(format!(
            "/tmp/aciddog-remote-{}/aciddog-remote-control/daemon.sock",
            unsafe { libc::getuid() }
        )),
    }
}

fn env_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ACIDDOG_ENV_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("aciddog-env/daemon.sock"),
        None => PathBuf::from(format!("/tmp/aciddog-env-{}/daemon.sock", unsafe {
            libc::getuid()
        })),
    }
}

fn model_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ACIDDOG_MODEL_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("aciddog-model/daemon.sock"),
        None => PathBuf::from(format!("/tmp/aciddog-model-{}/daemon.sock", unsafe {
            libc::getuid()
        })),
    }
}

fn memory_socket_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ACIDDOG_MEMORY_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("aciddog-memory/daemon.sock"),
        None => PathBuf::from(format!(
            "/tmp/aciddog-memory-{}/aciddog-memory/daemon.sock",
            unsafe { libc::getuid() }
        )),
    }
}

fn load_workspaces_dir(home: &Path) -> Result<PathBuf> {
    let config = home.join(".config/aciddog-web/config.wcl");
    load_workspaces_dir_at(home, &config)
}

fn load_workspaces_dir_at(home: &Path, config: &Path) -> Result<PathBuf> {
    if !config.exists() {
        return Ok(home.join("workspaces"));
    }
    let doc = Document::from_file(config)
        .map_err(|e| anyhow!("{e:?}"))
        .with_context(|| format!("failed to parse {}", config.display()))?;
    let value = doc
        .get("web")
        .and_then(|web| web.child("workspaces_dir"))
        .and_then(|field| field.value().ok());
    let Some(path) = value.as_ref().and_then(value_as_string) else {
        return Ok(home.join("workspaces"));
    };
    if path == "~" {
        Ok(home.to_path_buf())
    } else if let Some(rest) = path.strip_prefix("~/") {
        Ok(home.join(rest))
    } else {
        Ok(PathBuf::from(path))
    }
}

fn value_as_string(value: &Value) -> Option<String> {
    match value {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

/// Find a helper binary (aciddog-run / aciddog-pkg) in the places it lives:
/// next to the bridge's own executable (the workspace target dir in dev),
/// then the standard local install dirs. Callers fall back to a bare-name
/// PATH lookup when none of these hit.
fn locate_helper(name: &str) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    exe_dir
        .into_iter()
        .chain([
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/local/sbin"),
        ])
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn env_bool(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_directory_defaults_and_expands_home() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.wcl");
        assert_eq!(
            load_workspaces_dir_at(temp.path(), &config).unwrap(),
            temp.path().join("workspaces")
        );
        std::fs::write(&config, "web { workspaces_dir = \"~/projects\" }\n").unwrap();
        assert_eq!(
            load_workspaces_dir_at(temp.path(), &config).unwrap(),
            temp.path().join("projects")
        );
    }
}
