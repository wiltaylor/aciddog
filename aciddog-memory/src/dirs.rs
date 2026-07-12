use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Dirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_MEMORY_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self {
            config: env_path("ACIDDOG_MEMORY_CONFIG_DIR")
                .unwrap_or_else(|| xdg("XDG_CONFIG_HOME", &home, ".config").join("aciddog-memory")),
            data: env_path("ACIDDOG_MEMORY_DATA_DIR").unwrap_or_else(|| {
                xdg("XDG_DATA_HOME", &home, ".local/share").join("aciddog-memory")
            }),
            state: env_path("ACIDDOG_MEMORY_STATE_DIR").unwrap_or_else(|| {
                xdg("XDG_STATE_HOME", &home, ".local/state").join("aciddog-memory")
            }),
            runtime: env_path("ACIDDOG_MEMORY_RUNTIME_DIR").unwrap_or_else(|| {
                std::env::var_os("XDG_RUNTIME_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        PathBuf::from(format!("/tmp/aciddog-memory-{}", unsafe { libc::getuid() }))
                    })
                    .join("aciddog-memory")
            }),
        }
    }

    pub fn socket(&self) -> PathBuf {
        env_path("ACIDDOG_MEMORY_SOCKET").unwrap_or_else(|| self.runtime.join("daemon.sock"))
    }
    pub fn registry(&self) -> PathBuf {
        self.data.join("registry.json")
    }
    pub fn admin_token(&self) -> PathBuf {
        self.config.join("admin.token")
    }
    pub fn global_vaults(&self) -> PathBuf {
        self.data.join("vaults")
    }
    pub fn model_cache(&self) -> PathBuf {
        self.data.join("models")
    }
    pub fn lock(&self) -> PathBuf {
        self.data.join(".daemon.lock")
    }
    pub fn log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
fn xdg(name: &str, home: &Path, fallback: &str) -> PathBuf {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback))
}

pub fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}
