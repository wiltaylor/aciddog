use std::path::PathBuf;

pub use aciddog_common::dirs::ensure_private_dir;
use aciddog_common::dirs::{env_path, xdg_dir};

/// Resolved directory layout. Every path honours an `ACIDDOG_CLI_*` env override so
/// tests can point the whole tool at a temp tree.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// ~/.config/aciddog-cli — config.wcl
    pub config: PathBuf,
    /// ~/.local/state/aciddog-cli — token.json (0600 inside a 0700 dir)
    pub state: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_CLI_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));

        let config = env_path("ACIDDOG_CLI_CONFIG_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CONFIG_HOME", &home, ".config").join("aciddog-cli"));
        let state = env_path("ACIDDOG_CLI_STATE_DIR").unwrap_or_else(|| {
            xdg_dir("XDG_STATE_HOME", &home, ".local/state").join("aciddog-cli")
        });

        Dirs { config, state }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.wcl")
    }

    pub fn token_file(&self) -> PathBuf {
        self.state.join("token.json")
    }

    /// Create the state dir with 0700 permissions (the token lives here).
    pub fn ensure_state(&self) -> std::io::Result<()> {
        ensure_private_dir(&self.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_win() {
        unsafe { std::env::set_var("ACIDDOG_CLI_STATE_DIR", "/tmp/x/state") };
        let d = Dirs::resolve();
        assert_eq!(d.state, PathBuf::from("/tmp/x/state"));
        assert_eq!(d.token_file(), PathBuf::from("/tmp/x/state/token.json"));
        unsafe { std::env::remove_var("ACIDDOG_CLI_STATE_DIR") };
    }
}
