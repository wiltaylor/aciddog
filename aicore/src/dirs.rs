use std::path::{Path, PathBuf};

/// Resolved directory layout. Every path honours an `AICORE_*` env override so
/// tests can point the whole tool at a temp tree.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub home: PathBuf,
    /// ~/.config/aicore
    pub config: PathBuf,
    /// $XDG_RUNTIME_DIR/aicore — sockets + session registry
    pub runtime: PathBuf,
    /// ~/.cache/aicore — git clones, materialized extension assets
    pub cache: PathBuf,
    /// ~/.local/share/aicore — package store + deploy state
    pub data: PathBuf,
    /// ~/.local/state/aicore — logs
    pub state: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("AICORE_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));

        let config = env_path("AICORE_CONFIG_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CONFIG_HOME", &home, ".config").join("aicore"));
        let cache = env_path("AICORE_CACHE_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CACHE_HOME", &home, ".cache").join("aicore"));
        let data = env_path("AICORE_DATA_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_DATA_HOME", &home, ".local/share").join("aicore"));
        let state = env_path("AICORE_STATE_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_STATE_HOME", &home, ".local/state").join("aicore"));
        let runtime = env_path("AICORE_RUNTIME_DIR").unwrap_or_else(|| {
            match std::env::var_os("XDG_RUNTIME_DIR") {
                Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("aicore"),
                _ => PathBuf::from(format!("/tmp/aicore-{}", unsafe { libc::getuid() })),
            }
        });

        Dirs {
            home,
            config,
            runtime,
            cache,
            data,
            state,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.wcl")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.config.join("profiles")
    }

    pub fn user_lockfile(&self) -> PathBuf {
        self.config.join("user.lock.wcl")
    }

    pub fn git_cache(&self) -> PathBuf {
        self.cache.join("git")
    }

    pub fn ext_cache(&self) -> PathBuf {
        self.cache.join("ext")
    }

    pub fn store(&self) -> PathBuf {
        self.data.join("store")
    }

    pub fn user_deploy_state(&self) -> PathBuf {
        self.data.join("state").join("user.json")
    }

    pub fn log_file(&self) -> PathBuf {
        self.state.join("runner.log")
    }

    /// Create the runtime dir with 0700 permissions (sockets live here).
    pub fn ensure_runtime(&self) -> std::io::Result<()> {
        ensure_private_dir(&self.runtime)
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
        // Serialized by cargo running tests in one process per file; set + unset carefully.
        unsafe { std::env::set_var("AICORE_CONFIG_DIR", "/tmp/x/config") };
        let d = Dirs::resolve();
        assert_eq!(d.config, PathBuf::from("/tmp/x/config"));
        unsafe { std::env::remove_var("AICORE_CONFIG_DIR") };
    }
}
