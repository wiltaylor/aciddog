//! Startup configuration, read entirely from the environment.
//!
//! The bridge hosts the PTY sessions and is the security boundary in front of
//! them, so the credential + JWT settings live here and are validated at boot.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};

pub struct Config {
    /// `host:port` the HTTP server binds to. Localhost only by default.
    pub addr: String,
    /// Shell spawned in terminal panes.
    pub shell: String,
    /// Per-pane output ring buffer replayed to (re)connecting clients.
    pub scrollback_bytes: usize,
    /// Home directory: default pane cwd and the base for `~/.webui`.
    pub home: PathBuf,
    /// The single allowed username.
    pub user: String,
    /// bcrypt hash of the allowed password.
    pub pass_hash: String,
    /// HS256 signing secret for issued JWTs.
    pub jwt_secret: Vec<u8>,
    /// Lifetime of an issued token, in seconds.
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
    /// websockify TokenFile source: `<n>: localhost:(5900+n)` per live desktop.
    pub vnc_tokens: PathBuf,
    /// Root the fs/git endpoints are confined to (canonicalised).
    pub fs_root: PathBuf,
    /// File the cloudflared launcher writes the public tunnel URL to (absent
    /// or empty when no tunnel is running).
    pub tunnel_url_file: PathBuf,
    /// Timeout for slow agent-CLI plugin operations (git clones etc.).
    pub plugin_timeout_secs: u64,
}

impl Config {
    pub fn from_env() -> Result<Config> {
        let addr = env_or("HERDR_WEB_ADDR", "127.0.0.1:8787");

        let shell = match std::env::var("HERDR_WEB_SHELL") {
            Ok(v) if !v.trim().is_empty() => v,
            _ => std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into()),
        };

        let scrollback_bytes = env_or("HERDR_WEB_SCROLLBACK_BYTES", "262144")
            .parse()
            .context("HERDR_WEB_SCROLLBACK_BYTES must be a byte count")?;

        let user = std::env::var("HERDR_WEB_USER")
            .context("HERDR_WEB_USER must be set (the login username)")?;

        // Prefer a pre-computed bcrypt hash; fall back to hashing a plaintext
        // password at startup for convenience during development.
        let pass_hash = match std::env::var("HERDR_WEB_PASS_HASH") {
            Ok(h) if !h.trim().is_empty() => h,
            _ => {
                let plain = std::env::var("HERDR_WEB_PASS").map_err(|_| {
                    anyhow!("set HERDR_WEB_PASS_HASH (preferred) or HERDR_WEB_PASS")
                })?;
                if plain == "password" {
                    tracing::warn!(
                        "HERDR_WEB_PASS is the shipped default 'password' — anyone who can \
                         reach the published port can log in (and it is also the overseer \
                         OS password in the container). Change it before exposing this \
                         beyond localhost."
                    );
                }
                bcrypt::hash(plain, bcrypt::DEFAULT_COST)
                    .context("failed to hash HERDR_WEB_PASS")?
            }
        };

        let jwt_secret = match std::env::var("HERDR_WEB_JWT_SECRET") {
            Ok(s) if !s.trim().is_empty() => {
                if s.len() < 32 {
                    return Err(anyhow!(
                        "HERDR_WEB_JWT_SECRET must be at least 32 bytes (got {}); \
                         use a long random string, or unset it to get an ephemeral secret",
                        s.len()
                    ));
                }
                s.into_bytes()
            }
            _ => {
                // No secret configured: mint an ephemeral one so we never sign
                // with a predictable default. Tokens then become invalid across
                // restarts, which is acceptable for a personal tool.
                tracing::warn!(
                    "HERDR_WEB_JWT_SECRET not set — using an ephemeral secret; \
                     tokens will not survive a restart"
                );
                random_secret()?
            }
        };

        let token_ttl_secs = env_or("HERDR_WEB_TOKEN_TTL", "86400")
            .parse()
            .context("HERDR_WEB_TOKEN_TTL must be a number of seconds")?;

        // Agent control channel + paste scratch dir, under ~/.webui by default.
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        let webui_dir = home.join(".webui");
        let agent_socket = crate::agentsock::agent_socket_path();
        let pastes_dir = webui_dir.join("pastes");
        let vnc_tokens = webui_dir.join("vnc-tokens");

        // Confine the fs/git endpoints; canonicalise so the prefix check in
        // files.rs compares like with like (best-effort if the root is missing).
        let fs_root = match std::env::var("HERDR_WEB_FS_ROOT") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())),
        };
        let fs_root = std::fs::canonicalize(&fs_root).unwrap_or(fs_root);

        let tunnel_url_file = match std::env::var("HERDR_WEB_TUNNEL_URL_FILE") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => webui_dir.join("cloudflared").join("url"),
        };

        Ok(Config {
            addr,
            shell,
            scrollback_bytes,
            home,
            user,
            pass_hash,
            jwt_secret,
            token_ttl_secs,
            feature_desktop: env_bool("HERDR_WEB_DESKTOP"),
            feature_preview: env_bool("HERDR_WEB_PREVIEW"),
            preview_default_url: env_or("HERDR_WEB_PREVIEW_DEFAULT_URL", ""),
            agent_socket,
            pastes_dir,
            vnc_tokens,
            fs_root,
            tunnel_url_file,
            plugin_timeout_secs: env_or("HERDR_WEB_PLUGIN_TIMEOUT_SECS", "120")
                .parse()
                .context("HERDR_WEB_PLUGIN_TIMEOUT_SECS must be a number of seconds")?,
        })
    }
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

fn random_secret() -> Result<Vec<u8>> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut buf)
        .context("read /dev/urandom")?;
    Ok(buf.to_vec())
}
