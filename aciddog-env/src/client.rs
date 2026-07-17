//! CLI client over the daemon socket. Agent auth comes from
//! `ACIDDOG_ENV_TOKEN`; admin calls read the admin token file.

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::dirs::Dirs;

fn call(dirs: &Dirs, admin: bool, method: &str, params: Value) -> Result<Value> {
    let stream = std::os::unix::net::UnixStream::connect(dirs.socket())
        .context("env daemon is not running")?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let auth = if admin {
        std::fs::read_to_string(dirs.admin_token())?
            .trim()
            .to_string()
    } else {
        std::env::var("ACIDDOG_ENV_TOKEN").context("this agent has no environment grants")?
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

pub fn templates(dirs: &Dirs, json_output: bool) -> Result<()> {
    let value = call(dirs, false, "env.templates", json!({}))?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    for t in value["templates"].as_array().into_iter().flatten() {
        println!(
            "{:<24} {:<7} host={} vnc={}",
            t["name"].as_str().unwrap_or(""),
            t["backend"].as_str().unwrap_or(""),
            t["host"].as_str().unwrap_or("local"),
            t["vnc"].as_bool().unwrap_or(false),
        );
    }
    Ok(())
}

pub fn create(
    dirs: &Dirs,
    template: Option<&str>,
    spec: Option<&str>,
    name: Option<&str>,
    wait: bool,
) -> Result<()> {
    let mut params = json!({});
    match (template, spec) {
        (Some(t), None) => params["template"] = json!(t),
        (None, Some(s)) => params["spec"] = serde_json::from_str(s).context("invalid spec JSON")?,
        _ => bail!("pass a template name or --spec, not both"),
    }
    if let Some(name) = name {
        params["name"] = json!(name);
    }
    let created = call(dirs, false, "env.create", params)?;
    let id = created["environment"]["id"]
        .as_str()
        .context("daemon did not return an environment")?
        .to_string();
    if !wait {
        println!("{}", serde_json::to_string_pretty(&created)?);
        return Ok(());
    }
    loop {
        let v = call(dirs, false, "env.status", json!({"env": id}))?;
        match v["environment"]["status"].as_str().unwrap_or("") {
            "ready" => {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            "error" => bail!(
                "environment failed: {}",
                v["environment"]["error"].as_str().unwrap_or("unknown")
            ),
            _ => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

pub fn list(dirs: &Dirs, json_output: bool) -> Result<()> {
    let value = call(dirs, false, "env.list", json!({}))?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    for e in value["environments"].as_array().into_iter().flatten() {
        println!(
            "{:<16} {:<24} {:<9} machine={}",
            e["id"].as_str().unwrap_or(""),
            e["name"].as_str().unwrap_or(""),
            e["status"].as_str().unwrap_or(""),
            e["machine"].as_str().unwrap_or("-"),
        );
    }
    Ok(())
}

pub fn status(dirs: &Dirs, env: &str) -> Result<()> {
    print_call(
        dirs,
        false,
        "env.status",
        Some(&json!({"env": env}).to_string()),
    )
}

pub fn destroy(dirs: &Dirs, env: &str) -> Result<()> {
    print_call(
        dirs,
        false,
        "env.destroy",
        Some(&json!({"env": env}).to_string()),
    )
}
