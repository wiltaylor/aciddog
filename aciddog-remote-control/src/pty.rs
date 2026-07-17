use std::{
    collections::HashMap,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum PtyEvent {
    Output { shell: String, data: Vec<u8> },
    Exit { shell: String, code: Option<i32> },
}

pub struct PtyHandle {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl PtyHandle {
    pub fn input(&self, data: &[u8]) -> Result<()> {
        self.writer.lock().unwrap().write_all(data)?;
        self.writer.lock().unwrap().flush()?;
        Ok(())
    }
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master.lock().unwrap().resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }
    pub fn close(&self) {
        let _ = self.killer.lock().unwrap().kill();
    }
}

pub type Ptys = Arc<Mutex<HashMap<String, Arc<PtyHandle>>>>;
pub fn map() -> Ptys {
    Arc::new(Mutex::new(HashMap::new()))
}

pub fn spawn_shell(
    shell_id: &str,
    cols: u16,
    rows: u16,
    elevated: bool,
    events: mpsc::UnboundedSender<PtyEvent>,
) -> Result<Arc<PtyHandle>> {
    let (program, args) = default_shell(elevated);
    spawn(shell_id, &program, &args, None, &[], cols, rows, events)
}

#[allow(clippy::too_many_arguments)]
pub fn spawn(
    shell_id: &str,
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    cols: u16,
    rows: u16,
    events: mpsc::UnboundedSender<PtyEvent>,
) -> Result<Arc<PtyHandle>> {
    let pair = native_pty_system().openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let mut command = CommandBuilder::new(program);
    command.args(args);
    if let Some(cwd) = cwd {
        command.cwd(cwd)
    }
    for (k, v) in env {
        command.env(k, v)
    }
    command.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let writer = pair.master.take_writer()?;
    let mut reader = pair.master.try_clone_reader()?;
    let handle = Arc::new(PtyHandle {
        master: Mutex::new(pair.master),
        writer: Mutex::new(writer),
        killer: Mutex::new(killer),
    });
    let id = shell_id.to_string();
    let tx = events.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let _ = tx.send(PtyEvent::Output {
                        shell: id.clone(),
                        data: buf[..n].to_vec(),
                    });
                }
            }
        }
    });
    let id = shell_id.to_string();
    std::thread::spawn(move || {
        let code = child.wait().ok().map(|s| s.exit_code() as i32);
        let _ = events.send(PtyEvent::Exit { shell: id, code });
    });
    Ok(handle)
}

#[cfg(unix)]
fn default_shell(elevated: bool) -> (String, Vec<String>) {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    if elevated && unsafe { libc::geteuid() } != 0 {
        ("sudo".into(), vec!["-n".into(), shell, "-l".into()])
    } else {
        (shell, vec!["-l".into()])
    }
}
#[cfg(windows)]
fn default_shell(_elevated: bool) -> (String, Vec<String>) {
    ("powershell.exe".into(), vec!["-NoLogo".into()])
}
