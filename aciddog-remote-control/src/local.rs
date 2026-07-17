#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::{
    io::{BufRead, BufReader, Write},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    sync::mpsc,
};

use crate::{
    cli::{ShellCommand, VncCommand},
    daemon::Shared,
    dirs::Dirs,
    pty,
};

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    id: u64,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    auth: String,
}

#[cfg(unix)]
pub async fn serve(
    shared: Arc<Shared>,
    events: mpsc::UnboundedSender<pty::PtyEvent>,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    let socket = shared.dirs.socket();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(path=%socket.display(),"local RPC listener");
    loop {
        let (stream, _) = listener.accept().await?;
        let shared = shared.clone();
        let events = events.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut lines = tokio::io::BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let response = match serde_json::from_str::<Request>(&line) {
                    Ok(req) => {
                        match shared.dispatch(&req.auth, &req.method, &req.params, &events) {
                            Ok(v) => json!({"id":req.id,"result":v}),
                            Err(e) => json!({"id":req.id,"error":{"message":format!("{e:#}")}}),
                        }
                    }
                    Err(e) => json!({"id":null,"error":{"message":e.to_string()}}),
                };
                if write
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
    }
}
#[cfg(windows)]
pub async fn serve(
    _shared: Arc<Shared>,
    _events: mpsc::UnboundedSender<pty::PtyEvent>,
) -> Result<()> {
    bail!("daemon local RPC is currently supported on Unix hosts")
}

#[cfg(unix)]
fn call(dirs: &Dirs, admin: bool, method: &str, params: Value) -> Result<Value> {
    let stream = std::os::unix::net::UnixStream::connect(dirs.socket())
        .context("remote-control daemon is not running")?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let auth = if admin {
        std::fs::read_to_string(dirs.admin_token())?
            .trim()
            .to_string()
    } else {
        std::env::var("ACIDDOG_REMOTE_TOKEN").context("this agent has no remote-control grants")?
    };
    writeln!(
        writer,
        "{}",
        json!({"id":1,"method":method,"params":params,"auth":auth})
    )?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        bail!("{}", error["message"].as_str().unwrap_or("daemon error"))
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}
#[cfg(windows)]
fn call(_dirs: &Dirs, _admin: bool, _method: &str, _params: Value) -> Result<Value> {
    bail!("agent CLI local RPC is only used inside the Linux aciddog container")
}

pub fn print_call(dirs: &Dirs, admin: bool, method: &str, params: Option<&str>) -> Result<()> {
    let p = params
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    println!(
        "{}",
        serde_json::to_string_pretty(&call(dirs, admin, method, p)?)?
    );
    Ok(())
}
pub fn machines(dirs: &Dirs, json_output: bool) -> Result<()> {
    let value = call(dirs, false, "machine.list", json!({}))?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&value)?)
    } else {
        for m in value["machines"].as_array().into_iter().flatten() {
            println!(
                "{:<24} {:<7} {}",
                m["name"].as_str().unwrap_or(""),
                if m["online"].as_bool().unwrap_or(false) {
                    "online"
                } else {
                    "offline"
                },
                m["kind"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}
pub fn shell_command(dirs: &Dirs, command: ShellCommand) -> Result<()> {
    match command {
        ShellCommand::Open {
            machine,
            elevated,
            cols,
            rows,
        } => println!(
            "{}",
            serde_json::to_string_pretty(&call(
                dirs,
                false,
                "shell.open",
                json!({"machine":machine,"elevated":elevated,"cols":cols,"rows":rows})
            )?)?
        ),
        ShellCommand::Exec { shell, command } => println!(
            "{}",
            serde_json::to_string_pretty(&call(
                dirs,
                false,
                "shell.exec",
                json!({"shell":shell,"command":command.join(" ")})
            )?)?
        ),
        ShellCommand::Send { shell, data, raw } => println!(
            "{}",
            serde_json::to_string_pretty(&call(
                dirs,
                false,
                "shell.send",
                json!({"shell":shell,"data":base64::engine::general_purpose::STANDARD.encode(data),"raw":raw})
            )?)?
        ),
        ShellCommand::Read { shell, cursor } => println!(
            "{}",
            serde_json::to_string_pretty(&call(
                dirs,
                false,
                "shell.read",
                json!({"shell":shell,"cursor":cursor})
            )?)?
        ),
        ShellCommand::Resize { shell, cols, rows } => {
            call(
                dirs,
                false,
                "shell.resize",
                json!({"shell":shell,"cols":cols,"rows":rows}),
            )?;
        }
        ShellCommand::Close { shell } => {
            call(dirs, false, "shell.close", json!({"shell":shell}))?;
        }
        ShellCommand::Attach { shell } => attach(dirs, &shell)?,
    }
    Ok(())
}
pub fn vnc_command(dirs: &Dirs, command: VncCommand) -> Result<()> {
    let input = |machine: &str, events: Value| -> Result<()> {
        call(
            dirs,
            false,
            "vnc.input",
            json!({"machine":machine,"events":events}),
        )?;
        Ok(())
    };
    match command {
        VncCommand::Screenshot { machine, out } => {
            let v = call(dirs, false, "vnc.screenshot", json!({"machine":machine}))?;
            let source = v["path"].as_str().context("daemon did not return a path")?;
            let path = match out {
                Some(out) => {
                    std::fs::copy(source, &out)
                        .with_context(|| format!("copying screenshot to {}", out.display()))?;
                    let _ = std::fs::remove_file(source);
                    out.display().to_string()
                }
                None => source.to_string(),
            };
            println!(
                "{}",
                json!({"path":path,"width":v["width"],"height":v["height"]})
            );
        }
        VncCommand::Key { machine, chord } => input(&machine, json!([{"type":"key","key":chord}]))?,
        VncCommand::Type { machine, text } => {
            input(&machine, json!([{"type":"text","text":text}]))?
        }
        VncCommand::Move { machine, x, y } => {
            input(&machine, json!([{"type":"move","x":x,"y":y}]))?
        }
        VncCommand::Click {
            machine,
            x,
            y,
            button,
        } => input(
            &machine,
            json!([{"type":"click","x":x,"y":y,"button":button}]),
        )?,
        VncCommand::Scroll {
            machine,
            x,
            y,
            delta,
        } => input(
            &machine,
            json!([{"type":"scroll","x":x,"y":y,"delta":delta}]),
        )?,
        VncCommand::Input { machine, events } => input(
            &machine,
            serde_json::from_str(&events).context("events must be a JSON array")?,
        )?,
    }
    Ok(())
}
pub fn exec(dirs: &Dirs, machine: &str, elevated: bool, command: &str) -> Result<()> {
    let opened = call(
        dirs,
        false,
        "shell.open",
        json!({"machine":machine,"elevated":elevated,"cols":120,"rows":40}),
    )?;
    let shell = opened["shell"]["id"]
        .as_str()
        .context("daemon did not return shell id")?
        .to_string();
    call(
        dirs,
        false,
        "shell.exec",
        json!({"shell":shell,"command":command,"close":true}),
    )?;
    stream_until_exit(dirs, &shell)
}
fn stream_until_exit(dirs: &Dirs, shell: &str) -> Result<()> {
    let mut cursor = 0;
    loop {
        let v = call(
            dirs,
            false,
            "shell.read",
            json!({"shell":shell,"cursor":cursor}),
        )?;
        let data =
            base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap_or(""))?;
        std::io::stdout().write_all(&data)?;
        std::io::stdout().flush()?;
        cursor = v["cursor"].as_u64().unwrap_or(cursor);
        if v["shell"]["exited"].as_bool().unwrap_or(false) {
            let code = v["shell"]["exit_code"].as_i64().unwrap_or(1);
            if code != 0 {
                bail!("remote command exited with status {code}")
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn attach(dirs: &Dirs, shell: &str) -> Result<()> {
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    enable_raw_mode()?;
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
        }
    }
    let _guard = Guard;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_in = stop.clone();
    let dirs_in = dirs.clone();
    let shell_in = shell.to_string();
    std::thread::spawn(move || {
        let mut input = std::io::stdin();
        let mut buf = [0u8; 1024];
        while !stop_in.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(n) = std::io::Read::read(&mut input, &mut buf) {
                if n == 0 {
                    break;
                }
                let _ = call(
                    &dirs_in,
                    false,
                    "shell.send",
                    json!({"shell":shell_in,"data":base64::engine::general_purpose::STANDARD.encode(&buf[..n]),"raw":true}),
                );
            }
        }
    });
    let result = stream_until_exit(dirs, shell);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    result
}
