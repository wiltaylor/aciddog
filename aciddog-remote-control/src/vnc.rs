//! Minimal blocking RFB 3.8 client for agent screenshot/input control.
//!
//! Speaks just enough VNC to grab a framebuffer and inject keyboard/pointer
//! events into a machine's declared VNC endpoint (QEMU `-vnc unix:` sockets
//! and loopback TCP servers). Only the auth-less handshake is supported —
//! the QEMU default on these sockets. Modeled on vmlab's scripted-input
//! client; pointer coordinates are framebuffer pixels.

use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};

use anyhow::{Context, Result, bail};

use crate::model::VncEndpoint;

const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// Button-mask bits for `PointerEvent` (RFB 6.4.4).
const BTN_LEFT: u8 = 1;
const BTN_MIDDLE: u8 = 1 << 1;
const BTN_RIGHT: u8 = 1 << 2;
const BTN_SCROLL_UP: u8 = 1 << 3;
const BTN_SCROLL_DOWN: u8 = 1 << 4;

trait Transport: Read + Write {}
impl<T: Read + Write> Transport for T {}

pub struct VncClient {
    stream: Box<dyn Transport + Send>,
    pub width: u16,
    pub height: u16,
}

impl VncClient {
    pub fn connect(endpoint: &VncEndpoint) -> Result<Self> {
        let stream: Box<dyn Transport + Send> = match endpoint {
            #[cfg(unix)]
            VncEndpoint::Unix { path } => {
                let s = std::os::unix::net::UnixStream::connect(path)
                    .with_context(|| format!("connecting VNC socket {path}"))?;
                s.set_read_timeout(Some(IO_TIMEOUT))?;
                s.set_write_timeout(Some(IO_TIMEOUT))?;
                Box::new(s)
            }
            #[cfg(windows)]
            VncEndpoint::Unix { .. } => bail!("unix VNC endpoints are not supported on Windows"),
            VncEndpoint::Tcp { host, port } => {
                let s = TcpStream::connect((host.as_str(), *port))
                    .with_context(|| format!("connecting VNC endpoint {host}:{port}"))?;
                s.set_read_timeout(Some(IO_TIMEOUT))?;
                s.set_write_timeout(Some(IO_TIMEOUT))?;
                Box::new(s)
            }
        };
        let mut client = Self {
            stream,
            width: 0,
            height: 0,
        };
        client.handshake()?;
        Ok(client)
    }

    fn handshake(&mut self) -> Result<()> {
        let mut server_ver = [0u8; 12];
        self.stream.read_exact(&mut server_ver)?;
        self.stream.write_all(b"RFB 003.008\n")?;
        // Security handshake (3.7+): server lists types, we pick None (1).
        let count = self.read_u8()?;
        if count == 0 {
            let reason = self.read_string()?;
            bail!("VNC connection refused: {reason}");
        }
        let mut types = vec![0u8; count as usize];
        self.stream.read_exact(&mut types)?;
        if !types.contains(&1) {
            bail!("VNC server requires authentication (unsupported); offered {types:?}");
        }
        self.stream.write_all(&[1])?;
        if self.read_u32()? != 0 {
            bail!("VNC security handshake failed");
        }
        // ClientInit (shared) → ServerInit.
        self.stream.write_all(&[1])?;
        self.width = self.read_u16()?;
        self.height = self.read_u16()?;
        let mut pixel_format = [0u8; 16];
        self.stream.read_exact(&mut pixel_format)?;
        let _name = self.read_string()?;
        Ok(())
    }

    /// Grab one full framebuffer as tightly-packed RGB bytes.
    pub fn screenshot(&mut self) -> Result<Vec<u8>> {
        // Force a known pixel layout: 32bpp true-colour, little-endian,
        // red<<16 green<<8 blue<<0 — i.e. wire bytes [b,g,r,x].
        let mut set_format = [0u8; 20];
        set_format[4] = 32; // bits-per-pixel
        set_format[5] = 24; // depth
        set_format[6] = 0; // big-endian
        set_format[7] = 1; // true-colour
        set_format[8..10].copy_from_slice(&255u16.to_be_bytes()); // red max
        set_format[10..12].copy_from_slice(&255u16.to_be_bytes()); // green max
        set_format[12..14].copy_from_slice(&255u16.to_be_bytes()); // blue max
        set_format[14] = 16; // red shift
        set_format[15] = 8; // green shift
        set_format[16] = 0; // blue shift
        self.stream.write_all(&set_format)?;
        // SetEncodings: Raw only.
        self.stream.write_all(&[2, 0, 0, 1])?;
        self.stream.write_all(&0i32.to_be_bytes())?;
        // Non-incremental FramebufferUpdateRequest for the whole screen.
        let mut req = [0u8; 10];
        req[0] = 3;
        req[6..8].copy_from_slice(&self.width.to_be_bytes());
        req[8..10].copy_from_slice(&self.height.to_be_bytes());
        self.stream.write_all(&req)?;

        let width = self.width as usize;
        let height = self.height as usize;
        let mut rgb = vec![0u8; width * height * 3];
        loop {
            match self.read_u8()? {
                // FramebufferUpdate — servers answer a non-incremental
                // request with rects covering the full screen.
                0 => {
                    self.read_u8()?; // padding
                    let rects = self.read_u16()?;
                    for _ in 0..rects {
                        let x = self.read_u16()? as usize;
                        let y = self.read_u16()? as usize;
                        let w = self.read_u16()? as usize;
                        let h = self.read_u16()? as usize;
                        let encoding = self.read_u32()? as i32;
                        if encoding != 0 {
                            bail!("VNC server sent unsupported encoding {encoding}");
                        }
                        let mut row = vec![0u8; w * 4];
                        for dy in 0..h {
                            self.stream.read_exact(&mut row)?;
                            if y + dy >= height {
                                continue;
                            }
                            for dx in 0..w.min(width.saturating_sub(x)) {
                                let src = dx * 4;
                                let dst = ((y + dy) * width + x + dx) * 3;
                                rgb[dst] = row[src + 2]; // r
                                rgb[dst + 1] = row[src + 1]; // g
                                rgb[dst + 2] = row[src]; // b
                            }
                        }
                    }
                    return Ok(rgb);
                }
                1 => {
                    // SetColourMapEntries — skip.
                    self.read_u8()?;
                    self.read_u16()?;
                    let colours = self.read_u16()?;
                    let mut skip = vec![0u8; colours as usize * 6];
                    self.stream.read_exact(&mut skip)?;
                }
                2 => {} // Bell
                3 => {
                    // ServerCutText — skip.
                    let mut pad = [0u8; 3];
                    self.stream.read_exact(&mut pad)?;
                    let _ = self.read_string()?;
                }
                other => bail!("unexpected VNC server message {other}"),
            }
        }
    }

    /// Press or release one key (X11 keysym), RFB `KeyEvent` (type 4).
    pub fn key(&mut self, keysym: u32, down: bool) -> Result<()> {
        let mut msg = [0u8; 8];
        msg[0] = 4;
        msg[1] = u8::from(down);
        msg[4..8].copy_from_slice(&keysym.to_be_bytes());
        self.stream.write_all(&msg)?;
        Ok(())
    }

    /// Press all keysyms down (in order) then release them (reverse) — chord
    /// semantics, with holds so slow guests reliably latch the keystroke.
    pub fn chord(&mut self, keysyms: &[u32]) -> Result<()> {
        for &k in keysyms {
            self.key(k, true)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        std::thread::sleep(Duration::from_millis(40));
        for &k in keysyms.iter().rev() {
            self.key(k, false)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    pub fn text(&mut self, text: &str) -> Result<()> {
        for ch in text.chars() {
            let keysym = char_keysym(ch);
            self.key(keysym, true)?;
            std::thread::sleep(Duration::from_millis(15));
            self.key(keysym, false)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    /// Pointer state at (x, y) with the given button mask, RFB `PointerEvent`
    /// (type 5). Coordinates are framebuffer pixels, clamped to the screen.
    pub fn pointer(&mut self, x: i64, y: i64, mask: u8) -> Result<()> {
        let cx = x.clamp(0, self.width.saturating_sub(1) as i64) as u16;
        let cy = y.clamp(0, self.height.saturating_sub(1) as i64) as u16;
        let mut msg = [0u8; 6];
        msg[0] = 5;
        msg[1] = mask;
        msg[2..4].copy_from_slice(&cx.to_be_bytes());
        msg[4..6].copy_from_slice(&cy.to_be_bytes());
        self.stream.write_all(&msg)?;
        Ok(())
    }

    pub fn click(&mut self, x: i64, y: i64, button: u8) -> Result<()> {
        self.pointer(x, y, 0)?;
        std::thread::sleep(Duration::from_millis(40));
        self.pointer(x, y, button)?;
        std::thread::sleep(Duration::from_millis(60));
        self.pointer(x, y, 0)?;
        Ok(())
    }

    /// One scroll notch per unit of delta: positive scrolls up.
    pub fn scroll(&mut self, x: i64, y: i64, delta: i64) -> Result<()> {
        let button = if delta > 0 {
            BTN_SCROLL_UP
        } else {
            BTN_SCROLL_DOWN
        };
        for _ in 0..delta.unsigned_abs().min(20) {
            self.pointer(x, y, button)?;
            self.pointer(x, y, 0)?;
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        let mut b = [0u8; 1];
        self.stream.read_exact(&mut b)?;
        Ok(b[0])
    }
    fn read_u16(&mut self) -> Result<u16> {
        let mut b = [0u8; 2];
        self.stream.read_exact(&mut b)?;
        Ok(u16::from_be_bytes(b))
    }
    fn read_u32(&mut self) -> Result<u32> {
        let mut b = [0u8; 4];
        self.stream.read_exact(&mut b)?;
        Ok(u32::from_be_bytes(b))
    }
    fn read_string(&mut self) -> Result<String> {
        let len = self.read_u32()? as usize;
        if len > 1024 * 1024 {
            bail!("oversized VNC string");
        }
        let mut buf = vec![0u8; len];
        self.stream.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

pub fn button_mask(name: &str) -> Result<u8> {
    Ok(match name {
        "left" | "" => BTN_LEFT,
        "middle" => BTN_MIDDLE,
        "right" => BTN_RIGHT,
        other => bail!("unknown mouse button {other:?} (left|middle|right)"),
    })
}

/// Resolve a `+`-separated chord like "ctrl+alt+delete" to keysyms.
pub fn parse_chord(spec: &str) -> Result<Vec<u32>> {
    spec.split('+').map(name_keysym).collect()
}

fn name_keysym(name: &str) -> Result<u32> {
    let mut chars = name.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return Ok(char_keysym(ch));
    }
    Ok(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "esc" | "escape" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" => 0xff63,
        "space" => 0x20,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "shift" => 0xffe1,
        "ctrl" | "control" => 0xffe3,
        "alt" => 0xffe9,
        "altgr" => 0xffea,
        "super" | "meta" | "win" | "cmd" => 0xffeb,
        "capslock" => 0xffe5,
        key if key.starts_with('f')
            && key[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
        {
            0xffbe + (key[1..].parse::<u32>().unwrap() - 1)
        }
        other => bail!("unknown key name {other:?}"),
    })
}

/// X11 keysyms for Latin-1 match the codepoint; other BMP chars use the
/// Unicode keysym range. The server maps shifted symbols itself.
fn char_keysym(ch: char) -> u32 {
    let code = ch as u32;
    if code < 0x100 {
        code
    } else {
        0x0100_0000 + code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_and_key_names_resolve() {
        assert_eq!(
            parse_chord("ctrl+alt+delete").unwrap(),
            vec![0xffe3, 0xffe9, 0xffff]
        );
        assert_eq!(parse_chord("a").unwrap(), vec![0x61]);
        assert_eq!(parse_chord("f11").unwrap(), vec![0xffc8]);
        assert_eq!(char_keysym('€'), 0x0100_0000 + '€' as u32);
        assert!(parse_chord("bogus-key").is_err());
    }
}
