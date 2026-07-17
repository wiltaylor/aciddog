#![cfg_attr(windows, allow(dead_code))]

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = std::env::var_os("ACIDDOG_REMOTE_HOME_OVERRIDE")
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let xdg = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
                .join("aciddog-remote-control")
        };
        let runtime = std::env::var_os("ACIDDOG_REMOTE_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("aciddog-remote-{}", user_tag())))
            .join("aciddog-remote-control");
        Self {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
            state: xdg("XDG_STATE_HOME", ".local/state"),
            runtime,
        }
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        for path in [&self.config, &self.data, &self.state, &self.runtime] {
            private_dir(path)?;
        }
        private_dir(&self.state.join("transcripts"))?;
        private_dir(&self.state.join("screenshots"))
    }
    pub fn socket(&self) -> PathBuf {
        std::env::var_os("ACIDDOG_REMOTE_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.runtime.join("daemon.sock"))
    }
    pub fn admin_token(&self) -> PathBuf {
        self.config.join("admin.token")
    }
    pub fn database(&self) -> PathBuf {
        self.data.join("remote-control.sqlite3")
    }
    pub fn endpoint_config(&self) -> PathBuf {
        self.config.join("endpoint.json")
    }
    pub fn endpoint_key(&self) -> PathBuf {
        self.config.join("endpoint.key")
    }
    pub fn transcripts(&self) -> PathBuf {
        self.state.join("transcripts")
    }
    pub fn screenshots(&self) -> PathBuf {
        self.state.join("screenshots")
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

fn private_dir(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
