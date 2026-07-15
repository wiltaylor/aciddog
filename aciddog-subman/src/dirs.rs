use std::path::{Path, PathBuf};

/// Resolved directory layout for aciddog-subman. Every path honours an
/// `ACIDDOG_SUBMAN_*` env override so tests can point the whole tool at a
/// temp tree. The data dir holds credential snapshots and is created 0700.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub home: PathBuf,
    /// ~/.config/aciddog-subman — optional config.wcl
    pub config: PathBuf,
    /// ~/.local/share/aciddog-subman — account store + active-state
    pub data: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_SUBMAN_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));

        let config = env_path("ACIDDOG_SUBMAN_CONFIG_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CONFIG_HOME", &home, ".config").join("aciddog-subman"));
        let data = env_path("ACIDDOG_SUBMAN_DATA_DIR").unwrap_or_else(|| {
            xdg_dir("XDG_DATA_HOME", &home, ".local/share").join("aciddog-subman")
        });

        Dirs { home, config, data }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.wcl")
    }

    /// Active-account pointers: {"version":1,"active":{"claude":"work",...}}
    pub fn state_file(&self) -> PathBuf {
        self.data.join("state.json")
    }

    pub fn store(&self) -> PathBuf {
        self.data.join("store")
    }

    pub fn account_dir(&self, provider: &str, name: &str) -> PathBuf {
        self.store().join(provider).join(name)
    }

    pub fn lock_file(&self) -> PathBuf {
        self.data.join(".lock")
    }

    /// aciddog-pkg's per-subscription package overlay for a (harness,
    /// account) pair — the fake $HOME that `aciddog-pkg --scope sub` deploys
    /// into; materialize unions it over the real config dir. Read-only from
    /// subman's side. Path resolution mirrors aciddog-pkg/src/dirs.rs.
    pub fn pkg_overlay_dir(&self, harness: &str, account: &str) -> PathBuf {
        let data = env_path("ACIDDOG_PKG_DATA_DIR").unwrap_or_else(|| {
            xdg_dir("XDG_DATA_HOME", &self.home, ".local/share").join("aciddog-pkg")
        });
        data.join("subs").join(harness).join(account)
    }

    /// aciddog-run's runtime dir (session registry) — read-only, used to warn
    /// about live harness sessions before a credential swap. Path resolution
    /// mirrors aciddog-run/src/dirs.rs.
    pub fn run_runtime(&self) -> PathBuf {
        env_path("ACIDDOG_RUN_RUNTIME_DIR").unwrap_or_else(|| {
            match std::env::var_os("XDG_RUNTIME_DIR") {
                Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("aciddog-run"),
                _ => PathBuf::from(format!("/tmp/aciddog-run-{}", unsafe { libc::getuid() })),
            }
        })
    }
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn xdg_dir(var: &str, home: &Path, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.join(fallback),
    }
}

/// Create a directory (and parents) with 0700 permissions.
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
    {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_win() {
        unsafe { std::env::set_var("ACIDDOG_SUBMAN_DATA_DIR", "/tmp/x/data") };
        let d = Dirs::resolve();
        assert_eq!(d.data, PathBuf::from("/tmp/x/data"));
        unsafe { std::env::remove_var("ACIDDOG_SUBMAN_DATA_DIR") };
    }
}
