use std::path::{Path, PathBuf};

/// Resolved directory layout for aciddog-pkg. Every path honours an
/// `ACIDDOG_PKG_*` env override so tests can point the whole tool at a temp
/// tree. This is a slimmed copy of the runner's `Dirs` — the package manager
/// has its own namespace (`~/.config/aciddog-pkg`, `~/.local/share/aciddog-pkg`)
/// and shares no directories with `aciddog-run`.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub home: PathBuf,
    /// ~/.config/aciddog-pkg — config, repos, profiles, user lockfile
    pub config: PathBuf,
    /// ~/.cache/aciddog-pkg — git clones, materialized extension assets
    pub cache: PathBuf,
    /// ~/.local/share/aciddog-pkg — package store + deploy state
    pub data: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_PKG_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));

        let config = env_path("ACIDDOG_PKG_CONFIG_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CONFIG_HOME", &home, ".config").join("aciddog-pkg"));
        let cache = env_path("ACIDDOG_PKG_CACHE_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CACHE_HOME", &home, ".cache").join("aciddog-pkg"));
        let data = env_path("ACIDDOG_PKG_DATA_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_DATA_HOME", &home, ".local/share").join("aciddog-pkg"));

        Dirs {
            home,
            config,
            cache,
            data,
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

    pub fn store(&self) -> PathBuf {
        self.data.join("store")
    }

    pub fn user_deploy_state(&self) -> PathBuf {
        self.data.join("state").join("user.json")
    }

    // Per-subscription (harness, account) targets. The overlay dir is a fake
    // $HOME that subman's materialize unions over the real config dir; the
    // layout contract is documented in pkg/ops.rs and subman's isolate.rs.

    pub fn subs_dir(&self) -> PathBuf {
        self.data.join("subs")
    }

    pub fn sub_overlay_dir(&self, harness: &str, account: &str) -> PathBuf {
        self.subs_dir().join(harness).join(account)
    }

    pub fn sub_lockfile(&self, harness: &str, account: &str) -> PathBuf {
        self.config
            .join("subs")
            .join(harness)
            .join(format!("{account}.lock.wcl"))
    }

    pub fn sub_deploy_state(&self, harness: &str, account: &str) -> PathBuf {
        self.data
            .join("state")
            .join("subs")
            .join(harness)
            .join(format!("{account}.json"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_win() {
        unsafe { std::env::set_var("ACIDDOG_PKG_CONFIG_DIR", "/tmp/x/config") };
        let d = Dirs::resolve();
        assert_eq!(d.config, PathBuf::from("/tmp/x/config"));
        unsafe { std::env::remove_var("ACIDDOG_PKG_CONFIG_DIR") };
    }
}
