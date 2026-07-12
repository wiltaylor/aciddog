mod cli;
mod client;
mod daemon;
mod dirs;
mod embed;
mod model;
mod store;

use anyhow::{Context, Result, bail};
use clap::Parser;
use cli::{Cli, Command, LinkCmd, MemoryCmd, ModelCmd, ServiceCmd, SessionCmd, VaultCmd};
use serde_json::{Value, json};
use std::io::Read;

fn main() {
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("aciddog-memory: error: {e:#}");
            1
        }
    };
    std::process::exit(code)
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    let result = match cli.command {
        Command::Daemon => return daemon::run(dirs),
        Command::Service(command) => return service(&dirs, command),
        Command::Model(command) => return model(&dirs, command, cli.json),
        Command::Vault(command) => match command {
            VaultCmd::Create {
                name,
                scope,
                workspace,
                path,
            } => client::call(
                &dirs,
                "vault.create",
                json!({"name":name,"scope":scope,"workspace":workspace,"path":path}),
                true,
            )?,
            VaultCmd::List => client::call(&dirs, "vault.list", json!({}), true)?,
            VaultCmd::Remove { vault, workspace } => client::call(
                &dirs,
                "vault.remove",
                json!({"vault":vault,"workspace":workspace}),
                true,
            )?,
        },
        Command::Session(command) => match command {
            SessionCmd::Issue {
                agent,
                workspace,
                grants,
                ttl_secs,
            } => {
                let grants = grants
                    .into_iter()
                    .map(parse_grant)
                    .collect::<Result<Vec<_>>>()?;
                client::call(
                    &dirs,
                    "session.issue",
                    json!({"agent":agent,"workspace":workspace,"grants":grants,"ttl_secs":ttl_secs}),
                    true,
                )?
            }
            SessionCmd::Revoke { token } => {
                client::call(&dirs, "session.revoke", json!({"token":token}), true)?
            }
        },
        Command::Access => client::call(&dirs, "access.list", json!({}), false)?,
        Command::Memory(command) => match command {
            MemoryCmd::Add {
                vault,
                name,
                content,
                file,
            } => client::call(
                &dirs,
                "memory.add",
                json!({"vault":vault,"name":name,"content":read_content(content,file)?}),
                false,
            )?,
            MemoryCmd::Get { vault, name } => client::call(
                &dirs,
                "memory.get",
                json!({"vault":vault,"name":name}),
                false,
            )?,
            MemoryCmd::List { vault } => {
                client::call(&dirs, "memory.list", json!({"vault":vault}), false)?
            }
            MemoryCmd::Edit {
                vault,
                name,
                new_name,
                content,
                file,
            } => {
                let content = if content.is_some() || file.is_some() {
                    Some(read_content(content, file)?)
                } else {
                    None
                };
                client::call(
                    &dirs,
                    "memory.edit",
                    json!({"vault":vault,"name":name,"new_name":new_name,"content":content}),
                    false,
                )?
            }
            MemoryCmd::Rm { vault, name } => client::call(
                &dirs,
                "memory.remove",
                json!({"vault":vault,"name":name}),
                false,
            )?,
        },
        Command::Link(command) => match command {
            LinkCmd::Add {
                vault,
                source,
                relation,
                target,
            } => client::call(
                &dirs,
                "link.add",
                json!({"vault":vault,"source":source,"relation":relation,"target":target}),
                false,
            )?,
            LinkCmd::Rm {
                vault,
                source,
                relation,
                target,
            } => client::call(
                &dirs,
                "link.remove",
                json!({"vault":vault,"source":source,"relation":relation,"target":target}),
                false,
            )?,
            LinkCmd::List {
                vault,
                node,
                direction,
            } => client::call(
                &dirs,
                "link.list",
                json!({"vault":vault,"node":node,"direction":direction}),
                false,
            )?,
        },
        Command::Traverse {
            vault,
            name,
            direction,
            depth,
        } => client::call(
            &dirs,
            "traverse",
            json!({"vault":vault,"name":name,"direction":direction,"depth":depth}),
            false,
        )?,
        Command::Search {
            query,
            vault,
            limit,
        } => client::call(
            &dirs,
            "search",
            json!({"query":query,"vault":vault,"limit":limit}),
            false,
        )?,
        Command::Rpc { method, params } => {
            let params = params
                .map(|p| serde_json::from_str(&p))
                .transpose()?
                .unwrap_or_else(|| json!({}));
            client::call(&dirs, &method, params, false)?
        }
    };
    print_value(&result, cli.json);
    Ok(0)
}

fn parse_grant(value: String) -> Result<Value> {
    let (vault, access) = value
        .split_once('=')
        .context("grant must be VAULT=read|write")?;
    if !matches!(access, "read" | "write") {
        bail!("grant access must be read or write")
    };
    Ok(json!({"vault":vault,"access":access}))
}
fn read_content(content: Option<String>, file: Option<std::path::PathBuf>) -> Result<String> {
    if let Some(c) = content {
        return Ok(c);
    }
    if let Some(path) = file {
        return Ok(std::fs::read_to_string(path)?);
    }
    let mut value = String::new();
    std::io::stdin().read_to_string(&mut value)?;
    if value.is_empty() {
        bail!("content is required via --content, --file, or stdin")
    }
    Ok(value)
}
fn print_value(value: &Value, json_output: bool) {
    if json_output {
        println!("{}", serde_json::to_string_pretty(value).unwrap())
    } else {
        match value {
            Value::Array(items) => {
                for item in items {
                    println!("{}", serde_json::to_string(item).unwrap())
                }
            }
            Value::Object(map) if map.get("content").is_some() => {
                println!("{}", map["content"].as_str().unwrap_or(""))
            }
            _ => println!("{}", serde_json::to_string_pretty(value).unwrap()),
        }
    }
}

fn model(dirs: &dirs::Dirs, command: ModelCmd, json_output: bool) -> Result<i32> {
    match command {
        ModelCmd::Status => {
            let exists = dirs.model_cache().exists()
                && std::fs::read_dir(dirs.model_cache()).is_ok_and(|mut d| d.next().is_some());
            print_value(
                &json!({"downloaded":exists,"cache":dirs.model_cache()}),
                json_output,
            )
        }
        ModelCmd::Download => {
            let _ = embed::LocalEmbedder::load(&dirs.model_cache())?;
            print_value(
                &json!({"downloaded":true,"cache":dirs.model_cache()}),
                json_output,
            )
        }
    }
    Ok(0)
}

fn service(_dirs: &dirs::Dirs, command: ServiceCmd) -> Result<i32> {
    let home = ::dirs::home_dir().context("home directory is unavailable")?;
    let unit_dir = home.join(".config/systemd/user");
    let unit = unit_dir.join("aciddog-memory.service");
    match command {
        ServiceCmd::Install => {
            dirs::private_dir(&unit_dir)?;
            let exe = std::env::current_exe()?;
            let content = format!(
                "[Unit]\nDescription=Aciddog memory daemon\nAfter=network-online.target\n\n[Service]\nExecStart={} daemon\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                exe.display()
            );
            std::fs::write(&unit, content)?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", "--now", "aciddog-memory.service"])?;
            println!("installed {}", unit.display());
        }
        ServiceCmd::Uninstall => {
            let _ = systemctl(&["disable", "--now", "aciddog-memory.service"]);
            if unit.exists() {
                std::fs::remove_file(&unit)?;
            }
            systemctl(&["daemon-reload"])?;
            println!("uninstalled {}", unit.display());
        }
        ServiceCmd::Start => systemctl(&["start", "aciddog-memory.service"])?,
        ServiceCmd::Stop => systemctl(&["stop", "aciddog-memory.service"])?,
        ServiceCmd::Status => systemctl(&["status", "aciddog-memory.service"])?,
    }
    Ok(0)
}
fn systemctl(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("run systemctl --user")?;
    if !status.success() {
        bail!("systemctl --user {} failed", args.join(" "))
    }
    Ok(())
}
