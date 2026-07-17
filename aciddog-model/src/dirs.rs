use std::path::{Path, PathBuf};

use aciddog_common::dirs::{ensure_private_dir, env_path, xdg_dir};

/// XDG-style paths for the model daemon, with `ACIDDOG_MODEL_*` overrides so
/// the daemon can be isolated in tests.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_MODEL_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let scoped = |base: PathBuf| base.join("aciddog-model");
        let config = env_path("ACIDDOG_MODEL_CONFIG_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_CONFIG_HOME", &home, ".config")));
        let data = env_path("ACIDDOG_MODEL_DATA_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_DATA_HOME", &home, ".local/share")));
        let state = env_path("ACIDDOG_MODEL_STATE_DIR")
            .unwrap_or_else(|| scoped(xdg_dir("XDG_STATE_HOME", &home, ".local/state")));
        let runtime = env_path("ACIDDOG_MODEL_RUNTIME_DIR")
            .or_else(|| env_path("XDG_RUNTIME_DIR").map(|r| r.join("aciddog-model")))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("aciddog-model-{}", user_tag())));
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
        ensure_private_dir(&self.blobs())?;
        ensure_private_dir(&self.credentials())
    }
    pub fn socket(&self) -> PathBuf {
        env_path("ACIDDOG_MODEL_SOCKET").unwrap_or_else(|| self.runtime.join("daemon.sock"))
    }
    pub fn admin_token(&self) -> PathBuf {
        self.config.join("admin.token")
    }
    pub fn config_file(&self) -> PathBuf {
        env_path("ACIDDOG_MODEL_CONFIG_FILE").unwrap_or_else(|| self.config.join("config.wcl"))
    }
    pub fn database(&self) -> PathBuf {
        self.data.join("model.sqlite3")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.runtime.join("daemon.lock")
    }
    /// Content-addressed blob cache (`blobs/sha256/<hex>`).
    pub fn blobs(&self) -> PathBuf {
        self.data.join("blobs")
    }
    /// Registry credential store (gitcred-style dirs, one per credential).
    pub fn credentials(&self) -> PathBuf {
        self.config.join("registry-credentials")
    }
    /// Registry host → credential name assignments.
    pub fn registries_file(&self) -> PathBuf {
        self.config.join("registries.json")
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
