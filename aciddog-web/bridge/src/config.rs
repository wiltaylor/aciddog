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
    /// Issued agent API capabilities (0600 JSON). Persisted so a bridge
    /// restart does not 401 every already-running meta agent. Override:
    /// HERDR_WEB_API_TOKENS_FILE.
    pub api_tokens_file: PathBuf,
    /// Base URL granted agents are handed as `$ACIDDOG_URL`. Derived from
    /// `addr` (wildcard binds rewritten to loopback). Override:
    /// HERDR_WEB_SELF_URL.
    pub self_url: String,
    /// Self-update settings (see [`crate::selfupdate`]).
    pub update: UpdateConfig,
}

/// Everything the self-update flow needs to find on disk. Grouped so the
/// module's tests can build one without an entire [`Config`].
#[derive(Clone, Debug)]
pub struct UpdateConfig {
    /// Run history + the bridge↔helper handoff records. Override:
    /// HERDR_WEB_UPDATE_DIR.
    pub dir: PathBuf,
    /// Volume-backed shadow bin dir (`sets/<run>/`, `current`, `previous`)
    /// prepended to PATH by the container entrypoint. Deliberately not
    /// `~/.local/bin` — that is the npm/harness prefix. Override:
    /// ACIDDOG_SELFUPDATE_BIN_DIR.
    pub bin_dir: PathBuf,
    /// Clean source checkout binary builds run from. Never a ticket worktree.
    /// Override: ACIDDOG_SELFUPDATE_SOURCE.
    pub source_dir: PathBuf,
    /// Detached restart/rollback helper shipped by the image. Override:
    /// ACIDDOG_SELFUPDATE_HELPER.
    pub helper_bin: PathBuf,
    /// How long a restarted bridge has to answer `/api/health` before the
    /// helper rolls the binaries back. Override:
    /// ACIDDOG_SELFUPDATE_DEADLINE_SECS.
    pub health_deadline_secs: u64,
    /// Ceiling on one build step (forge sync, pnpm, cargo). Override:
    /// ACIDDOG_SELFUPDATE_BUILD_TIMEOUT_SECS.
    pub build_timeout_secs: u64,
    /// The `aciddog-updater` sidecar's unix socket and admin token, shared
    /// with the main container over a volume (Phase 2). Absent = the updater
    /// is not installed and container swaps are unavailable. Overrides:
    /// ACIDDOG_UPDATER_SOCKET / ACIDDOG_UPDATER_ADMIN_TOKEN_FILE.
    pub updater_sock: PathBuf,
    pub updater_admin_token: PathBuf,
}

impl UpdateConfig {
    fn from_env(home: &Path, data_home: &Path, workspaces_dir: &Path) -> Result<UpdateConfig> {
        Ok(UpdateConfig {
            dir: path_env("HERDR_WEB_UPDATE_DIR")
                .unwrap_or_else(|| data_home.join("aciddog-web/updates")),
            bin_dir: path_env("ACIDDOG_SELFUPDATE_BIN_DIR")
                .unwrap_or_else(|| data_home.join("aciddog/bin")),
            // The deploy's own checkout: workspace `aciddog`, repo `aciddog`.
            source_dir: path_env("ACIDDOG_SELFUPDATE_SOURCE")
                .unwrap_or_else(|| workspaces_dir.join("aciddog/aciddog")),
            helper_bin: path_env("ACIDDOG_SELFUPDATE_HELPER")
                .unwrap_or_else(|| PathBuf::from("/usr/local/bin/aciddog-selfupdate-helper")),
            health_deadline_secs: env_or("ACIDDOG_SELFUPDATE_DEADLINE_SECS", "180")
                .parse()
                .context("ACIDDOG_SELFUPDATE_DEADLINE_SECS must be a number of seconds")?,
            build_timeout_secs: env_or("ACIDDOG_SELFUPDATE_BUILD_TIMEOUT_SECS", "3600")
                .parse()
                .context("ACIDDOG_SELFUPDATE_BUILD_TIMEOUT_SECS must be a number of seconds")?,
            updater_sock: path_env("ACIDDOG_UPDATER_SOCKET")
                .unwrap_or_else(|| PathBuf::from("/run/aciddog-updater/updater.sock")),
            updater_admin_token: path_env("ACIDDOG_UPDATER_ADMIN_TOKEN_FILE")
                .unwrap_or_else(|| PathBuf::from("/run/aciddog-updater/admin.token")),
        }
        .normalized(home))
    }

    /// `~`-relative overrides are the one shape an operator is likely to type
    /// into compose; expand them here rather than creating a literal `~` dir.
    fn normalized(mut self, home: &Path) -> UpdateConfig {
        for path in [
            &mut self.dir,
            &mut self.bin_dir,
            &mut self.source_dir,
            &mut self.helper_bin,
            &mut self.updater_sock,
            &mut self.updater_admin_token,
        ] {
            if let Ok(rest) = path.strip_prefix("~") {
                *path = home.join(rest);
            }
        }
        self
    }
}

/// A non-empty path from the environment.
fn path_env(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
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

        let api_tokens_file = match std::env::var("HERDR_WEB_API_TOKENS_FILE") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => match std::env::var("XDG_DATA_HOME") {
                Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
                _ => home.join(".local/share"),
            }
            .join("aciddog-web/api-tokens.json"),
        };

        let data_home = match std::env::var("XDG_DATA_HOME") {
            Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
            _ => home.join(".local/share"),
        };
        let update = UpdateConfig::from_env(&home, &data_home, &workspaces_dir)?;

        let self_url = match std::env::var("HERDR_WEB_SELF_URL") {
            Ok(u) if !u.trim().is_empty() => u.trim().trim_end_matches('/').to_string(),
            _ => self_url_from_addr(&host, &port),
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
            workspaces_dir,
            gitcred_dir,
            pkg_drafts_dir,
            test_runs_dir,
            api_tokens_file,
            self_url,
            update,
        })
    }
}

#[cfg(test)]
impl Config {
    /// A minimal config rooted at `root`, for tests that need an `AppState`
    /// (the API-grant policy layer). Nothing here touches the environment or
    /// the user's real state directories.
    pub fn for_tests(root: &Path, jwt_secret: Option<String>) -> Config {
        Config {
            addr: "127.0.0.1:0".into(),
            shell: "/bin/sh".into(),
            scrollback_bytes: 4096,
            home: root.to_path_buf(),
            jwt_secret,
            token_ttl_secs: 3600,
            feature_desktop: false,
            feature_preview: false,
            preview_default_url: String::new(),
            agent_socket: root.join("agent.sock"),
            pastes_dir: root.join("pastes"),
            fs_root: root.to_path_buf(),
            tunnel_url_file: root.join("tunnel-url"),
            pkg_timeout_secs: 30,
            pkg_bin: None,
            // Never a bare name: PATH would resolve it to the real binary and
            // a unit test that reaches a spawn path would drive the live
            // machine — `aciddog-run run claude` daemonises an agent that
            // outlives the test binary. Absolute and nonexistent, so the
            // spawn fails closed and loudly instead. Same reasoning as the
            // `None`s above; see `test_fixtures_never_name_a_bare_binary`.
            aciddog_run_bin: "/nonexistent/aciddog-run".into(),
            aciddog_task_bin: "/nonexistent/aciddog-task".into(),
            subman_bin: None,
            taskd_sock: root.join("taskd.sock"),
            memory_sock: root.join("memory.sock"),
            memory_admin_token: root.join("memory.token"),
            remote_sock: root.join("remote.sock"),
            remote_admin_token: root.join("remote.token"),
            remote_native_url: "ws://127.0.0.1:8791".into(),
            endpoint_bin_dir: root.join("endpoint"),
            workspaces_dir: root.join("workspaces"),
            gitcred_dir: root.join("gitcred"),
            pkg_drafts_dir: root.join("pkg-drafts"),
            test_runs_dir: root.join("test-runs"),
            api_tokens_file: root.join("api-tokens.json"),
            self_url: "http://127.0.0.1:8787".into(),
            update: UpdateConfig {
                dir: root.join("updates"),
                bin_dir: root.join("selfupdate-bin"),
                source_dir: root.join("source"),
                helper_bin: root.join("selfupdate-helper"),
                health_deadline_secs: 30,
                build_timeout_secs: 60,
                updater_sock: root.join("updater.sock"),
                updater_admin_token: root.join("updater.token"),
            },
        }
    }
}

/// `http://{host}:{port}`, with a wildcard bind rewritten to loopback — a
/// granted agent runs on this host, and `0.0.0.0` is not a dialable address.
fn self_url_from_addr(host: &str, port: &str) -> String {
    let host = match host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" | "*" => "127.0.0.1",
        other => other,
    };
    // Bare IPv6 literals need brackets in a URL authority.
    if host.contains(':') && !host.starts_with('[') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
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
    fn self_url_rewrites_wildcard_binds_to_loopback() {
        assert_eq!(
            self_url_from_addr("127.0.0.1", "8787"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            self_url_from_addr("0.0.0.0", "8080"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(self_url_from_addr("::", "8080"), "http://127.0.0.1:8080");
        assert_eq!(self_url_from_addr("", "8080"), "http://127.0.0.1:8080");
        assert_eq!(
            self_url_from_addr("bridge.internal", "9000"),
            "http://bridge.internal:9000"
        );
        // A concrete IPv6 literal keeps its address but gains brackets.
        assert_eq!(self_url_from_addr("::1", "8787"), "http://[::1]:8787");
    }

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

    /* ------------- the test fixtures must not name a real binary ---------- */

    /// The value half of the guard. A bare name is resolved through `PATH` to
    /// the real installed binary, and `aciddog-run run <harness>` daemonises
    /// an agent that reparents to init and outlives the test binary — nothing
    /// in the bridge, the daemon or the reap paths can even see it
    /// afterwards, because it registers no agent, task, workspace or pane.
    #[test]
    fn config_for_tests_never_names_a_bare_binary() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = Config::for_tests(temp.path(), None);
        for (field, bin) in [
            ("aciddog_run_bin", &cfg.aciddog_run_bin),
            ("aciddog_task_bin", &cfg.aciddog_task_bin),
        ] {
            assert!(
                bin.contains('/'),
                "{field} is {bin:?}: a bare name, which PATH resolves to the \
                 real binary — use an absolute, nonexistent path"
            );
            assert!(
                !Path::new(bin).exists(),
                "{field} is {bin:?}, which exists: a unit test reaching a \
                 spawn path must fail closed, not run something"
            );
        }
        // The `Option` fields say the same thing by being absent.
        assert!(cfg.pkg_bin.is_none());
        assert!(cfg.subman_bin.is_none());
    }

    /// Names PATH resolves. Every one of these is a real binary on a dev or
    /// deploy box, whatever a test's comment claims about the environment.
    const BARE_BINARIES: [&str; 3] = ["\"aciddog-run\"", "\"aciddog-task\"", "\"aciddog-subman\""];

    /// Shapes that turn a name into the thing a child process is spawned
    /// from. A name used as a *name* (a lookup key, a table entry, an error
    /// message) matches none of these.
    const BINARY_USES: [&str; 6] = [
        ".into()",
        "_bin",
        "Command::new(",
        "String::from(",
        ".to_string()",
        ".to_owned()",
    ];

    /// Files whose test regions mention a bare name for a reason. Verified
    /// inert: `selfupdate/binaries.rs` holds the table of binary *names* the
    /// image ships and the `smoke()` cases, which point at paths inside a
    /// tempdir and never resolve anything through PATH.
    const ALLOWED_FILES: [&str; 1] = ["selfupdate/binaries.rs"];

    /// The source half of the guard, and the load-bearing one: the leak this
    /// exists for came from a struct literal in a test helper
    /// (`sessions::tests::make_with_gitcred`), not from `Config::for_tests` —
    /// so no assertion on `for_tests` could ever have caught it. Same
    /// reasoning as `every_aciddog_run_spawn_scrubs_the_ambient_environment`
    /// in `aciddog-run/tests/`.
    #[test]
    fn test_fixtures_never_name_a_bare_binary() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        for file in rust_sources(&src) {
            let rel = file.strip_prefix(&src).unwrap().display().to_string();
            if ALLOWED_FILES.contains(&rel.as_str()) {
                continue;
            }
            let source = std::fs::read_to_string(&file).unwrap();
            let lines: Vec<&str> = source.lines().collect();
            for (start, end) in test_regions(&lines) {
                for (offset, line) in lines[start..=end].iter().enumerate() {
                    let bare = BARE_BINARIES.iter().any(|name| line.contains(name));
                    let used = BINARY_USES.iter().any(|use_| line.contains(use_));
                    if bare && used {
                        offenders.push(format!("  {rel}:{}: {}", start + offset + 1, line.trim()));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these test fixtures name a binary PATH resolves to the real one — \
             a spawn from a unit test then leaks a live agent nothing reaps. \
             Point them at an absolute inert path (`/bin/true`) or an absolute \
             nonexistent one:\n{}",
            offenders.join("\n")
        );
    }

    /// A guard that scans nothing passes forever. This pins that the region
    /// walk really covers the helper the leak came from — an earlier cut of
    /// it stopped at the `use super::*;` on the first line of every `mod
    /// tests` and reported the whole crate clean.
    #[test]
    fn the_source_guard_covers_the_helper_the_leak_came_from() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sessions/mod.rs");
        let source = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        let helper = lines
            .iter()
            .position(|line| line.contains("fn make_with_gitcred("))
            .expect("sessions::tests::make_with_gitcred");
        let regions = test_regions(&lines);
        assert!(
            regions.iter().any(|(s, e)| (*s..=*e).contains(&helper)),
            "make_with_gitcred (line {}) is in no #[cfg(test)] region: {regions:?}",
            helper + 1
        );
        // …and the walk stops where the item does, rather than swallowing the
        // production code after a test-only method in the middle of an impl.
        let mark = lines
            .iter()
            .position(|line| line.contains("fn mark_agent_for_test("))
            .expect("Sessions::mark_agent_for_test");
        let (_, end) = regions
            .iter()
            .find(|(s, e)| (*s..=*e).contains(&mark))
            .unwrap();
        assert!(*end < helper, "the mid-impl region ran on past its item");
    }

    #[test]
    fn test_regions_end_with_their_item() {
        let source = "\
#[cfg(test)]
use x::y;
fn loose() {}
impl Thing {
    #[cfg(test)]
    fn only_in_tests(&self) {
        if x {
            y;
        }
    }

    fn production(&self) {}
}
#[cfg(test)]
mod tests {
    use super::*;
    fn helper() {}
}
";
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(test_regions(&lines), vec![(0, 1), (4, 9), (13, 17)]);
    }

    /// Every `.rs` file under `dir`, recursively.
    fn rust_sources(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(rust_sources(&path));
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// Inclusive line-index ranges covered by a `#[cfg(test)]` item. rustfmt
    /// puts an item's closing brace at the attribute's own indent, which is
    /// what makes this reliable without parsing Rust — and it matters that it
    /// is a region rather than "everything after the first `#[cfg(test)]`",
    /// because several modules here carry a test-only method in the middle of
    /// a production `impl`.
    fn test_regions(lines: &[&str]) -> Vec<(usize, usize)> {
        let mut regions = Vec::new();
        for (start, line) in lines.iter().enumerate() {
            if line.trim() != "#[cfg(test)]" {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            let closing = " ".repeat(indent) + "}";
            let mut end = start;
            let mut opened = false;
            for (offset, line) in lines[start + 1..].iter().enumerate() {
                end = start + 1 + offset;
                if !opened {
                    // An item with no block (`#[cfg(test)] use …;`) ends on
                    // its own statement.
                    if line.contains('{') {
                        opened = true;
                    } else if line.trim_end().ends_with(';') {
                        break;
                    }
                } else if line.trim_end() == closing {
                    break;
                }
            }
            regions.push((start, end));
        }
        regions
    }
}
