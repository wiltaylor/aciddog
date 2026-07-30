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

/// The fake sibling installation: every binary the bridge forks and every
/// daemon it dials, standing in one throwaway root (#35).
///
/// **Why it lives beside [`Config`].** A sibling reaches the bridge through
/// exactly one of two mechanisms — a subprocess ([`crate::pkg::run_bin_env`])
/// or a unix socket ([`crate::jsonrpc::Rpc`]) — and in both cases the *handle*
/// is a field of this struct. So "install a fake sibling" is, mechanically,
/// "point a `Config` field at something the test owns", and there is no second
/// place that could know both halves. The socket half delegates to
/// [`crate::jsonrpc::testing`] rather than reimplementing the protocol, for the
/// same reason #29 hoisted that there: three opinions about one wire format is
/// the thing being avoided.
///
/// **Nothing here is a mock framework.** A fake binary is a real `#!/bin/sh`
/// file, spawned as a real child through the real runner, and a fake daemon is
/// a real listener on a real unix socket. What the fake buys is not "no fork"
/// but *hermeticity*: before this, a test that reached a spawn path either
/// drove the live machine or was written not to reach it at all — which is why
/// `pkgdraft::publish` had 683 lines and no tests.
///
/// The one sibling family it cannot serve is the PATH-resolved one (playwright,
/// npm — `pkg::find_binary`, no `Config` field): faking those means prepending
/// to `PATH`, which is one process-global slot shared by every test in the
/// binary. See [`Siblings::install`].
#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};

    use super::Config;

    /// One scripted answer. The child's whole argv, space-joined, is matched
    /// against `prefix` as a *prefix* — callers name the subcommand and let
    /// the variable tail (a tempdir path, a package list) fall off the end.
    pub(crate) struct Answer {
        prefix: String,
        stdout: String,
        stderr: String,
        code: i32,
    }

    impl Answer {
        /// A successful call: this argv prefix prints `stdout` and exits 0.
        pub(crate) fn ok(prefix: &str, stdout: impl Into<String>) -> Answer {
            Answer {
                prefix: prefix.to_string(),
                stdout: stdout.into(),
                stderr: String::new(),
                code: 0,
            }
        }

        /// A CLI that ran and refused — stderr and a non-zero status, which is
        /// what `pkg::cli_failure` reads.
        pub(crate) fn fail(prefix: &str, stderr: impl Into<String>, code: i32) -> Answer {
            Answer {
                prefix: prefix.to_string(),
                stdout: String::new(),
                stderr: stderr.into(),
                code,
            }
        }
    }

    /// A fake sibling binary and the record of what the bridge asked it.
    pub(crate) struct FakeBin {
        pub(crate) path: PathBuf,
        calls: PathBuf,
        stdin: PathBuf,
    }

    impl FakeBin {
        /// Every invocation's argv, space-joined, in order. The assertion
        /// `pkgdraft::publish` needs is a *sequence* — the fan-out's whole
        /// subject is which targets were visited and in what order.
        pub(crate) fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(&self.calls)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        /// Whatever was piped to the child — the one path a secret travels on
        /// purpose (`subman login zai --api-key -`), so it must never be
        /// asserted from argv.
        pub(crate) fn stdin(&self) -> String {
            std::fs::read_to_string(&self.stdin).unwrap_or_default()
        }
    }

    /// Which socket sibling a fake daemon stands in for. Named rather than
    /// taking a path so a test cannot serve the memory daemon on the
    /// remote-control socket and still pass.
    #[derive(Clone, Copy)]
    pub(crate) enum Daemon {
        Memory,
        RemoteControl,
        Task,
    }

    pub(crate) struct Siblings {
        dir: PathBuf,
    }

    impl Siblings {
        /// A fake installation rooted beside the config's own tempdir. Takes
        /// `&Config` rather than the root path so a caller cannot point one at
        /// a directory the config knows nothing about.
        pub(crate) fn new(cfg: &Config) -> Siblings {
            let dir = cfg.home.join("fake-siblings");
            std::fs::create_dir_all(&dir).unwrap();
            Siblings { dir }
        }

        /// Install a fake `name` and point `cfg`'s handle for it at the stub.
        ///
        /// The name→field mapping is exhaustive and panics on anything else,
        /// because the alternative is silent: a test that "installed" a fake
        /// nothing resolves to would run the *real* binary from `PATH` and
        /// pass or fail on what happens to be on the host — the failure mode
        /// this whole seam exists to remove. Two families have no field:
        /// playwright and npm are `pkg::find_binary` lookups.
        pub(crate) fn install(&self, cfg: &mut Config, name: &str, answers: &[Answer]) -> FakeBin {
            let bin = self.write_stub(name, answers);
            match name {
                "aciddog-pkg" => cfg.pkg_bin = Some(bin.path.clone()),
                "aciddog-subman" => cfg.subman_bin = Some(bin.path.clone()),
                "aciddog-run" => cfg.aciddog_run_bin = bin.path.display().to_string(),
                "aciddog-task" => cfg.aciddog_task_bin = bin.path.display().to_string(),
                other => panic!(
                    "no Config handle for sibling {other:?} — it is resolved through PATH, and \
                     a fake that nothing points at leaves the real binary in play"
                ),
            }
            bin
        }

        /// The stub itself. Private: a stub nothing points at is the exact
        /// hazard [`Siblings::install`] exists to close, so the two steps do
        /// not come apart.
        fn write_stub(&self, name: &str, answers: &[Answer]) -> FakeBin {
            let path = self.dir.join(name);
            let calls = self.dir.join(format!("{name}.calls"));
            let stdin = self.dir.join(format!("{name}.stdin"));
            let mut script = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> {calls}\n\
                 # Drain stdin whatever the caller sent: null gives EOF at once,\n\
                 # a pipe would otherwise leave the parent's write half hanging.\n\
                 cat >> {stdin}\n\
                 case \"$*\" in\n",
                calls = sh_quote(&calls.display().to_string()),
                stdin = sh_quote(&stdin.display().to_string()),
            );
            for answer in answers {
                script.push_str(&format!(
                    "  {pattern}*)\n    printf '%s' {stdout}\n    printf '%s' {stderr} >&2\n    exit {code};;\n",
                    pattern = sh_quote(&answer.prefix),
                    stdout = sh_quote(&answer.stdout),
                    stderr = sh_quote(&answer.stderr),
                    code = answer.code,
                ));
            }
            // An unscripted call is a loud failure, never a silent success: a
            // fan-out that visits a target the test did not expect is exactly
            // the bug these tests are for.
            script.push_str(&format!(
                "  *)\n    echo \"{name}: unscripted call: $*\" >&2\n    exit 127;;\nesac\n"
            ));
            write_executable(&path, &script);
            FakeBin { path, calls, stdin }
        }

        /// The admin credential a running daemon leaves behind, without the
        /// daemon. On its own it is the "socket dead, token present" half of
        /// unavailability; every `daemon*` call below writes it first, because
        /// a listener with no token file reads to the bridge as a daemon that
        /// never started (`memory::admin_token`).
        pub(crate) fn credential(&self, cfg: &Config, which: Daemon) -> &'static str {
            const TOKEN: &str = "adm1n-t0ken";
            if let Some(path) = which.token(cfg) {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                // With the trailing newline the daemon's own `writeln!` leaves:
                // the client trims it, and a fake that wrote none could not
                // catch a client that stopped.
                std::fs::write(path, format!("{TOKEN}\n")).unwrap();
            }
            TOKEN
        }

        /// Serve `reply` on the socket `cfg` names for `which`.
        pub(crate) fn daemon<F>(&self, cfg: &Config, which: Daemon, reply: F)
        where
            F: Fn(serde_json::Value) -> Vec<String> + Send + Sync + 'static,
        {
            self.credential(cfg, which);
            let socket = which.socket(cfg);
            if let Some(parent) = socket.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            crate::jsonrpc::testing::serve(socket, reply);
        }

        /// A daemon that hands the request straight back, so a test can assert
        /// on the bytes a thin wrapper actually put on the wire.
        pub(crate) fn daemon_echo(&self, cfg: &Config, which: Daemon) {
            self.credential(cfg, which);
            let socket = which.socket(cfg);
            if let Some(parent) = socket.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            crate::jsonrpc::testing::serve_echo(socket);
        }
    }

    impl Daemon {
        fn socket<'a>(&self, cfg: &'a Config) -> &'a Path {
            match self {
                Daemon::Memory => &cfg.memory_sock,
                Daemon::RemoteControl => &cfg.remote_sock,
                Daemon::Task => &cfg.taskd_sock,
            }
        }

        /// The task daemon accepts no credential — `Rpc::at` sends none — so
        /// it has no token file to plant.
        fn token<'a>(&self, cfg: &'a Config) -> Option<&'a Path> {
            match self {
                Daemon::Memory => Some(&cfg.memory_admin_token),
                Daemon::RemoteControl => Some(&cfg.remote_admin_token),
                Daemon::Task => None,
            }
        }
    }

    /// One `'`-quoted shell word. Everything a stub interpolates is a path or
    /// a JSON blob chosen by the test, but a `'` in either would otherwise end
    /// the quote and turn the rest of the fixture into script.
    fn sh_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', r"'\''"))
    }

    /// Write `script` to `path` and make it executable — **from a child
    /// process, deliberately**. The obvious `fs::write` + `set_permissions`
    /// version looks correct and is not, so use this for anything that will be
    /// exec'd.
    ///
    /// On Linux `execve` refuses a file that is open for writing *anywhere on
    /// the machine* (`ETXTBSY`, "Text file busy"), and a write handle in this
    /// process leaks into every child another thread forks while it is open:
    /// `fork`/`posix_spawn` copy the fd table but **share the file
    /// description**, so our own `close` does not drop the kernel's write
    /// count — the forked child holds it until its `exec` clears the
    /// `O_CLOEXEC` fd. A test binary that spawns children out of ~500 tests
    /// therefore has a window it cannot close from the writing side at all.
    ///
    /// That is the `Text file busy` flake #19's `fake_runner` showed, and
    /// `Siblings::write_stub` had it too: 150 runs of the suite on this tree
    /// failed 5 times — twice in `routes::agents`, three times in
    /// `pkgdraft::publish`, where an unrunnable stub surfaces as an empty
    /// `calls()` list rather than as an obvious exec failure. So the two are
    /// one bug and this is one fix.
    ///
    /// Measured directly, four threads writing-then-exec'ing against six
    /// spawning `/bin/true`: in-process, **3892 ETXTBSY in 46557 execs**;
    /// adding `flush()` + `sync_all()` + an explicit `drop()` before the chmod
    /// changed nothing (**4055 in 43351**) — the handle was already closed, so
    /// "close it harder" cannot be the fix, and neither the flush nor the
    /// close was ever the missing step. Writing from a child: **0 in 21143**.
    /// The only write handle now lives in a process this one never forks from,
    /// so there is nothing for a concurrent spawn to inherit. A sleep or a
    /// retry would only narrow the window.
    ///
    /// The script travels in argv rather than on stdin so the call stays one
    /// blocking step, and through `printf '%s'` rather than `echo` so no byte
    /// of it is interpreted on the way.
    ///
    /// **What is still outside.** `git`'s `ssh_spy` and `gitrepo`'s `deny.sh`
    /// write exec'd stubs in-process and carry exactly this race; they were
    /// left alone only because concurrent work owned those two files.
    ///
    /// Two more *look* like candidates and are not — annotated where they sit
    /// rather than converted, so the next sweep does not re-flag them.
    /// `pkg`'s executable-bit test only ever `stat`s its file, and the mode
    /// flip 0o644 → 0o755 is its whole subject, which a writer that always
    /// chmods 755 cannot express; `selfupdate::binaries`' link-check fixture
    /// asserts that *nothing* execs its file. The exposure is being exec'd,
    /// not carrying an exec bit: a fixture written and only read back has
    /// none, and converting it would be noise.
    pub(crate) fn write_executable(path: &Path, script: &str) {
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#)
            .arg("sh")
            .arg(script)
            .arg(path)
            .status()
            .unwrap_or_else(|e| panic!("write fake binary {}: {e}", path.display()));
        assert!(status.success(), "write fake binary {}", path.display());
    }

    /// `Config::for_tests` rooted in a fresh tempdir, with the directories a
    /// sibling test needs already present.
    pub(crate) fn config(root: &Path) -> Config {
        let cfg = Config::for_tests(root, None);
        std::fs::create_dir_all(&cfg.pkg_drafts_dir).unwrap();
        std::fs::create_dir_all(&cfg.gitcred_dir).unwrap();
        cfg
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

    /* ---------- a test config must not name a real binary either ---------- */

    /// A bare name is resolved through `PATH` to the real installed binary,
    /// and `aciddog-run run <harness>` daemonises an agent that reparents to
    /// init and outlives the test binary — nothing in the bridge, the daemon
    /// or the reap paths can even see it afterwards, because it registers no
    /// agent, task, workspace or pane (t-baa63c101d9f).
    ///
    /// This used to be one half of a pair: the other half grepped every
    /// `#[cfg(test)]` region in the crate for the same names, because the
    /// leak came from a struct literal in `sessions::tests`, where no
    /// assertion on `Config` could reach it. That grep is gone (#17). The
    /// session store now spawns through a `PtyHost` seam whose only test
    /// adapter forks nothing, so the hazard it policed is structural rather
    /// than conventional there. It is *not* structural here: `aciddog_run_bin`
    /// and `aciddog_task_bin` still reach real `Command::new` calls in
    /// taskman, pkg and the test runner, so the value half stays.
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

    /* ------------------- the fake sibling adapter itself ------------------ */

    /// A test tool that quietly stops working is worse than none: every
    /// assertion built on it would keep passing. So the adapter's own three
    /// claims are pinned here — the stub is wired into the field the bridge
    /// resolves, it records what it was asked, and an argv nobody scripted is
    /// a *failure* rather than a silent success (#35).
    #[tokio::test]
    async fn a_fake_sibling_answers_records_and_refuses_the_unscripted() {
        use super::testing::{Answer, Siblings};

        let temp = tempfile::tempdir().unwrap();
        let mut cfg = super::testing::config(temp.path());
        let siblings = Siblings::new(&cfg);
        let fake = siblings.install(
            &mut cfg,
            "aciddog-pkg",
            &[
                Answer::ok("repo list --json", r#"{"repos":[]}"#),
                Answer::fail("repo add", "remote rejected", 2),
            ],
        );
        // The wiring half: the bridge's own resolver has to find it, or the
        // real binary is still in play.
        assert_eq!(cfg.pkg_bin.as_deref(), Some(fake.path.as_path()));

        let run = crate::pkg::run_pkg(
            &cfg,
            &["repo", "list", "--json"],
            None,
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(
            crate::pkg::json_result(run).unwrap(),
            serde_json::json!({"repos": []})
        );

        // A refusal keeps its status and its stderr, which is what
        // `pkg::cli_failure` renders.
        let run = crate::pkg::run_pkg(
            &cfg,
            &["repo", "add", "https://example.invalid/r"],
            None,
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(run.output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&run.output.stderr).contains("remote rejected"));

        // …and an argv the fixture never described must not look like an
        // empty success — a fan-out visiting an unexpected target is exactly
        // the bug these fakes are for.
        let run = crate::pkg::run_pkg(
            &cfg,
            &["sub", "list", "--json"],
            None,
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(run.output.status.code(), Some(127));
        assert!(String::from_utf8_lossy(&run.output.stderr).contains("unscripted call"));

        assert_eq!(
            fake.calls(),
            vec![
                "repo list --json",
                "repo add https://example.invalid/r",
                "sub list --json",
            ]
        );
    }

    /// The other mechanism, wired the same way: the socket path and the admin
    /// credential are both `Config` fields, and a client that reads either
    /// wrongly reports "the daemon is not installed" rather than failing.
    #[tokio::test]
    async fn a_fake_daemon_serves_the_socket_the_config_names() {
        use super::testing::{Daemon, Siblings};

        let temp = tempfile::tempdir().unwrap();
        let cfg = super::testing::config(temp.path());
        let siblings = Siblings::new(&cfg);
        siblings.daemon(&cfg, Daemon::Memory, |request| {
            vec![serde_json::json!({"jsonrpc": "2.0", "id": request["id"],
                                   "result": {"dialled": request["method"]}})
            .to_string()]
        });
        let seen = crate::jsonrpc::Rpc::at(&cfg.memory_sock)
            .call("vault.list", serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(seen["dialled"], "vault.list");
        // The credential the daemon leaves on disk, newline and all.
        assert_eq!(
            std::fs::read_to_string(&cfg.memory_admin_token).unwrap(),
            "adm1n-t0ken\n"
        );
        // …and it is *this* daemon's socket, not another sibling's.
        assert!(!cfg.remote_sock.exists());
    }

    /// The stub is a shell script, so a single quote in a scripted answer —
    /// which every git and npm error message has — must not end the quoted
    /// word and turn the rest of the fixture into commands.
    #[tokio::test]
    async fn a_scripted_answer_may_contain_shell_metacharacters() {
        use super::testing::{Answer, Siblings};

        let temp = tempfile::tempdir().unwrap();
        let mut cfg = super::testing::config(temp.path());
        let siblings = Siblings::new(&cfg);
        siblings.install(
            &mut cfg,
            "aciddog-pkg",
            &[Answer::fail(
                "update",
                "fatal: repository 'x' not found; `rm -rf /` $(uname)",
                1,
            )],
        );
        let run = crate::pkg::run_pkg(
            &cfg,
            &["update", "a"],
            None,
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&run.output.stderr),
            "fatal: repository 'x' not found; `rm -rf /` $(uname)"
        );
    }
}
