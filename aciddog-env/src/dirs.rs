use std::path::{Path, PathBuf};

use aciddog_common::dirs::{ensure_private_dir, env_path, xdg_dir};

/// XDG-style paths for the env daemon, with `ACIDDOG_ENV_*` overrides so the
/// daemon can be isolated in tests.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_ENV_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let scoped = |base: PathBuf| base.join("aciddog-env");
        let config = env_path("ACIDDOG_ENV_CONFIG_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_CONFIG_HOME", &home, ".config")));
        let data = env_path("ACIDDOG_ENV_DATA_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_DATA_HOME", &home, ".local/share")));
        let state = env_path("ACIDDOG_ENV_STATE_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_STATE_HOME", &home, ".local/state")));
        let runtime = env_path("ACIDDOG_ENV_RUNTIME_DIR")
            .or_else(|| env_path("XDG_RUNTIME_DIR").map(|r| r.join("aciddog-env")))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("aciddog-env-{}", user_tag())));
        Self {
            config,
            data,
            state,
            runtime,
        }
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        for path in [&self.config, &self.data, &self.state, &self.runtime] {
            ensure_private_dir(path)?;
        }
        ensure_private_dir(&self.envs())
    }
    pub fn socket(&self) -> PathBuf {
        env_path("ACIDDOG_ENV_SOCKET").unwrap_or_else(|| self.runtime.join("daemon.sock"))
    }
    pub fn admin_token(&self) -> PathBuf {
        self.config.join("admin.token")
    }
    pub fn config_file(&self) -> PathBuf {
        env_path("ACIDDOG_ENV_CONFIG_FILE").unwrap_or_else(|| self.config.join("config.wcl"))
    }
    pub fn database(&self) -> PathBuf {
        self.data.join("env.sqlite3")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.runtime.join("daemon.lock")
    }
    /// Per-environment work dirs (copied vmlab labs live here).
    pub fn envs(&self) -> PathBuf {
        self.data.join("envs")
    }
}

#[cfg(unix)]
fn user_tag() -> String {
    unsafe { libc::getuid() }.to_string()
}
#[cfg(windows)]
fn user_tag() -> String {
    std::process::id().to_string()
}

pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)
    }
    #[cfg(not(unix))]
    std::fs::write(path, bytes)
}
