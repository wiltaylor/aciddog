//! A headless herdr TUI client on a bridge-controlled PTY, run purely to give
//! herdr a terminal size (herdr sizes its panes to the attached client). The
//! bridge resizes this PTY to match the connected web viewports, so herdr
//! renders at the size the browser can display without wrapping.

use std::io::Read;
use std::sync::Mutex;

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};

pub struct HerdrClient {
    master: Mutex<Box<dyn MasterPty + Send>>,
    size: Mutex<(u16, u16)>,
}

impl HerdrClient {
    /// Spawn `herdr` on a fresh PTY at the given size. Returns None on failure
    /// (the bridge continues without dynamic sizing).
    pub fn spawn(cols: u16, rows: u16) -> Option<HerdrClient> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .ok()?;

        let mut cmd = CommandBuilder::new("herdr");
        cmd.env("TERM", "xterm-256color");
        if let Ok(home) = std::env::var("HOME") {
            cmd.env("HOME", home);
        }

        let mut child = pair.slave.spawn_command(cmd).ok()?;
        drop(pair.slave); // parent doesn't hold the slave

        // Drain the client's output so its PTY never blocks.
        if let Ok(mut reader) = pair.master.try_clone_reader() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            });
        }
        // Reap the child if it exits.
        std::thread::spawn(move || {
            let _ = child.wait();
        });

        tracing::info!("herdr sizing client up ({cols}x{rows})");
        Some(HerdrClient {
            master: Mutex::new(pair.master),
            size: Mutex::new((cols, rows)),
        })
    }

    /// Resize the client's terminal (herdr resizes its panes to match).
    pub fn resize(&self, cols: u16, rows: u16) {
        let cols = cols.max(20);
        let rows = rows.max(8);
        {
            let mut cur = self.size.lock().unwrap();
            if *cur == (cols, rows) {
                return;
            }
            *cur = (cols, rows);
        }
        if let Ok(master) = self.master.lock() {
            let _ = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
            tracing::debug!("herdr sizing client → {cols}x{rows}");
        }
    }
}
