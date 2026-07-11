use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine as _;
use portable_pty::MasterPty;
use serde_json::{Value, json};

use super::{emu::Emulator, pty, registry, term};
use crate::dirs::Dirs;

#[derive(Debug, Clone)]
pub struct OutputChunk {
    pub seq: u64,
    pub bytes: Vec<u8>,
}

pub struct Attachments {
    next_id: AtomicU64,
    sizes: Mutex<HashMap<u64, (u16, u16)>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    emu: Arc<Mutex<Emulator>>,
}

impl Attachments {
    pub fn new(master: Arc<Mutex<Box<dyn MasterPty + Send>>>, emu: Arc<Mutex<Emulator>>) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sizes: Mutex::new(HashMap::new()),
            master,
            emu,
        }
    }

    pub fn add(&self, rows: u16, cols: u16) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.sizes.lock().unwrap().insert(id, sane_size(rows, cols));
        self.apply_size();
        id
    }

    pub fn resize(&self, id: u64, rows: u16, cols: u16) -> bool {
        let mut sizes = self.sizes.lock().unwrap();
        let Some(size) = sizes.get_mut(&id) else {
            return false;
        };
        *size = sane_size(rows, cols);
        drop(sizes);
        self.apply_size();
        true
    }

    pub fn remove(&self, id: u64) {
        self.sizes.lock().unwrap().remove(&id);
        self.apply_size();
    }

    pub fn count(&self) -> usize {
        self.sizes.lock().unwrap().len()
    }

    fn apply_size(&self) {
        let size = self
            .sizes
            .lock()
            .unwrap()
            .values()
            .copied()
            .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1)));
        if let Some((rows, cols)) = size {
            if let Ok(master) = self.master.lock() {
                let _ = master.resize(pty::size(rows, cols));
            }
            self.emu.lock().unwrap().resize(rows, cols);
        }
    }
}

fn sane_size(rows: u16, cols: u16) -> (u16, u16) {
    (rows.max(1), cols.max(1))
}

pub fn attach(dirs: &Dirs, session: Option<u32>) -> Result<i32> {
    let entry = registry::pick(dirs, session)?;
    attach_entry(&entry)
}

fn attach_entry(entry: &registry::SessionEntry) -> Result<i32> {
    let stream = UnixStream::connect(&entry.socket)
        .with_context(|| format!("failed to connect to {}", entry.socket))?;
    let writer = Arc::new(Mutex::new(stream.try_clone()?));
    let (rows, cols) = term::size();
    send(
        &writer,
        json!({
            "jsonrpc":"2.0", "id":1, "method":"terminal.attach",
            "params":{"rows":rows,"cols":cols}
        }),
    )?;

    let guard = term::RawGuard::new();
    let detached = Arc::new(AtomicBool::new(false));
    spawn_input(Arc::clone(&writer), Arc::clone(&detached));
    spawn_resize(Arc::clone(&writer), Arc::clone(&detached), rows, cols);

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut exit_code = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let value: Value = serde_json::from_str(&line)?;
        if value.get("id") == Some(&json!(1)) {
            if let Some(err) = value.get("error") {
                anyhow::bail!(
                    "attach failed: {}",
                    err["message"].as_str().unwrap_or("unknown error")
                );
            }
            redraw(&value["result"]["screen"])?;
        } else if value["method"] == "terminal.output" {
            if let Some(encoded) = value["params"]["data"].as_str() {
                let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
                let mut stdout = std::io::stdout().lock();
                stdout.write_all(&bytes)?;
                stdout.flush()?;
            }
        } else if value["method"] == "session.exited" {
            exit_code = value["params"]["exit_code"].as_i64().unwrap_or(1) as i32;
            break;
        }
    }
    detached.store(true, Ordering::SeqCst);
    drop(guard);
    Ok(exit_code)
}

fn spawn_input(writer: Arc<Mutex<UnixStream>>, detached: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        let mut buf = [0u8; 4096];
        let mut escape = false;
        while !detached.load(Ordering::SeqCst) {
            let Ok(n) = input.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            let mut out = Vec::with_capacity(n);
            for &byte in &buf[..n] {
                if escape {
                    escape = false;
                    if byte == b'd' {
                        detached.store(true, Ordering::SeqCst);
                        let _ = send(
                            &writer,
                            json!({"jsonrpc":"2.0","method":"terminal.detach","params":{}}),
                        );
                        if let Ok(stream) = writer.lock() {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                        return;
                    }
                    if byte == 0x1d {
                        out.push(byte);
                    } else {
                        out.extend_from_slice(&[0x1d, byte]);
                    }
                } else if byte == 0x1d {
                    escape = true;
                } else {
                    out.push(byte);
                }
            }
            if !out.is_empty() {
                let data = base64::engine::general_purpose::STANDARD.encode(out);
                if send(
                    &writer,
                    json!({"jsonrpc":"2.0","method":"terminal.input","params":{"data":data}}),
                )
                .is_err()
                {
                    break;
                }
            }
        }
        if escape {
            let data = base64::engine::general_purpose::STANDARD.encode([0x1d]);
            let _ = send(
                &writer,
                json!({"jsonrpc":"2.0","method":"terminal.input","params":{"data":data}}),
            );
        }
        detached.store(true, Ordering::SeqCst);
        if let Ok(stream) = writer.lock() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    });
}

fn spawn_resize(writer: Arc<Mutex<UnixStream>>, detached: Arc<AtomicBool>, rows: u16, cols: u16) {
    std::thread::spawn(move || {
        let mut previous = (rows, cols);
        while !detached.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
            let size = term::size();
            if size != previous {
                previous = size;
                let _ = send(
                    &writer,
                    json!({"jsonrpc":"2.0","method":"terminal.resize","params":{"rows":size.0,"cols":size.1}}),
                );
            }
        }
    });
}

fn send(writer: &Arc<Mutex<UnixStream>>, value: Value) -> std::io::Result<()> {
    let mut stream = writer.lock().unwrap();
    writeln!(stream, "{value}")?;
    stream.flush()
}

fn redraw(screen: &Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(b"\x1b[2J\x1b[H")?;
    if let Some(cells) = screen["cells"].as_array() {
        for (row, cells) in cells.iter().enumerate() {
            if row > 0 {
                out.write_all(b"\r\n")?;
            }
            if let Some(cells) = cells.as_array() {
                for cell in cells {
                    write_cell(&mut out, cell)?;
                }
            }
        }
    } else if let Some(lines) = screen["lines"].as_array() {
        for (row, line) in lines.iter().enumerate() {
            if row > 0 {
                out.write_all(b"\r\n")?;
            }
            out.write_all(line.as_str().unwrap_or("").as_bytes())?;
        }
    }
    out.write_all(b"\x1b[0m")?;
    let row = screen["cursor"]["row"].as_u64().unwrap_or(0) + 1;
    let col = screen["cursor"]["col"].as_u64().unwrap_or(0) + 1;
    write!(out, "\x1b[{row};{col}H")?;
    if screen["cursor"]["visible"].as_bool().unwrap_or(true) {
        out.write_all(b"\x1b[?25h")?;
    } else {
        out.write_all(b"\x1b[?25l")?;
    }
    out.flush()?;
    Ok(())
}

fn write_cell(out: &mut impl Write, cell: &Value) -> std::io::Result<()> {
    out.write_all(b"\x1b[0m")?;
    if cell["bold"].as_bool() == Some(true) {
        out.write_all(b"\x1b[1m")?;
    }
    if cell["italic"].as_bool() == Some(true) {
        out.write_all(b"\x1b[3m")?;
    }
    if cell["underline"].as_bool() == Some(true) {
        out.write_all(b"\x1b[4m")?;
    }
    if cell["inverse"].as_bool() == Some(true) {
        out.write_all(b"\x1b[7m")?;
    }
    write_color(out, &cell["fg"], true)?;
    write_color(out, &cell["bg"], false)?;
    out.write_all(cell["c"].as_str().unwrap_or(" ").as_bytes())
}

fn write_color(out: &mut impl Write, color: &Value, foreground: bool) -> std::io::Result<()> {
    let base = if foreground { 38 } else { 48 };
    if let Some(index) = color.as_u64() {
        write!(out, "\x1b[{base};5;{index}m")?;
    } else if let Some(rgb) = color.as_array().filter(|v| v.len() == 3) {
        write!(out, "\x1b[{base};2;{};{};{}m", rgb[0], rgb[1], rgb[2])?;
    }
    Ok(())
}
