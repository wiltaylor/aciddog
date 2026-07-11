use std::path::{Path, PathBuf};

/// Resolved directory layout. Every path honours an `ACIDDOG_TASK_*` env override so
/// tests can point the whole tool at a temp tree.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// ~/.config/aciddog-task
    pub config: PathBuf,
    /// ~/.local/share/aciddog-task — state.json + daemon lock
    pub data: PathBuf,
    /// ~/.local/state/aciddog-task — logs (daemon + spawned agents)
    pub state: PathBuf,
    /// $XDG_RUNTIME_DIR/aciddog-task — the daemon socket
    pub runtime: PathBuf,
}

impl Dirs {
    pub fn resolve() -> Self {
        let home = env_path("ACIDDOG_TASK_HOME_OVERRIDE")
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));

        let config = env_path("ACIDDOG_TASK_CONFIG_DIR")
            .unwrap_or_else(|| xdg_dir("XDG_CONFIG_HOME", &home, ".config").join("aciddog-task"));
        let data = env_path("ACIDDOG_TASK_DATA_DIR").unwrap_or_else(|| {
            xdg_dir("XDG_DATA_HOME", &home, ".local/share").join("aciddog-task")
        });
        let state = env_path("ACIDDOG_TASK_STATE_DIR").unwrap_or_else(|| {
            xdg_dir("XDG_STATE_HOME", &home, ".local/state").join("aciddog-task")
        });
        let runtime =
            env_path("ACIDDOG_TASK_RUNTIME_DIR").unwrap_or_else(|| {
                match std::env::var_os("XDG_RUNTIME_DIR") {
                    Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("aciddog-task"),
                    _ => PathBuf::from(format!("/tmp/aciddog-task-{}", unsafe { libc::getuid() })),
                }
            });

        Dirs {
            config,
            data,
            state,
            runtime,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.wcl")
    }

    /// The daemon socket. `ACIDDOG_TASK_SOCKET` overrides the full path — this is
    /// what the daemon injects into spawned agents and what clients honour first.
    pub fn socket_path(&self) -> PathBuf {
        env_path("ACIDDOG_TASK_SOCKET").unwrap_or_else(|| self.runtime.join("daemon.sock"))
    }

    pub fn state_file(&self) -> PathBuf {
        self.data.join("state.json")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.data.join(".daemon.lock")
    }

    pub fn log_file(&self) -> PathBuf {
        self.state.join("daemon.log")
    }

    /// stdout/stderr of spawned ephemeral aciddog-run processes.
    pub fn agent_log_file(&self, agent_id: &str) -> PathBuf {
        self.state.join("agents").join(format!("{agent_id}.log"))
    }

    /// Create the runtime dir with 0700 permissions (the socket lives here).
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
        unsafe { std::env::set_var("ACIDDOG_TASK_DATA_DIR", "/tmp/x/data") };
        let d = Dirs::resolve();
        assert_eq!(d.data, PathBuf::from("/tmp/x/data"));
        unsafe { std::env::remove_var("ACIDDOG_TASK_DATA_DIR") };
    }

    #[test]
    fn socket_env_override_wins() {
        unsafe { std::env::set_var("ACIDDOG_TASK_SOCKET", "/tmp/custom.sock") };
        let d = Dirs::resolve();
        assert_eq!(d.socket_path(), PathBuf::from("/tmp/custom.sock"));
        unsafe { std::env::remove_var("ACIDDOG_TASK_SOCKET") };
        let d = Dirs::resolve();
        assert_eq!(d.socket_path(), d.runtime.join("daemon.sock"));
    }
}
