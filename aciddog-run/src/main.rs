mod cli;
mod config;
mod dirs;
mod hookclient;
mod runner;
mod system_prompt;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command};

fn main() {
    let cli = Cli::parse();
    let exit = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aciddog-run: error: {err:#}");
            1
        }
    };
    std::process::exit(exit);
}

/// Copilot's global-switch path: make `spec` the active aciddog-subman
/// account before launching (its CLI has no config-dir env var, so it can't
/// use the shared per-account workspaces claude/codex use in runner::creds).
/// Shell-out keeps subman the sole owner of its store lock; switching to
/// the already-active account is idempotent. The spec is resolved through
/// runner::creds so a qualified `copilot/main` reaches `subman switch` as the
/// bare account name it validates.
fn select_subscription(harness: &str, spec: &str) -> Result<()> {
    let (provider, name) = runner::creds::resolve_global_switch(harness, spec)?;
    let bin = std::env::var("ACIDDOG_RUN_SUBMAN_BIN").unwrap_or_else(|_| "aciddog-subman".into());
    let status = std::process::Command::new(&bin)
        .args(["switch", &provider, &name])
        .status()
        .map_err(|e| {
            anyhow::anyhow!("failed to run '{bin}' (is aciddog-subman installed?): {e}")
        })?;
    if !status.success() {
        anyhow::bail!("aciddog-subman switch {provider} {name} failed ({status})");
    }
    Ok(())
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    let config = config::Config::load(cli.config.as_deref(), &dirs)?;

    match cli.command {
        Command::Run {
            harness,
            subscription,
            task_agent,
            task_agent_id,
            detach,
            agent_name,
            resume_session,
            model,
            prompt,
            system_prompt,
            system_prompt_mode,
            disable_tool,
            args,
        } => {
            // Claude/Codex/pi/omp subscriptions use isolated, shared
            // per-account workspaces (resolved inside run_session); Copilot
            // flips the global account; the rest reject.
            if let Some(name) = &subscription
                && runner::creds::isolated_providers(&harness).is_empty()
            {
                select_subscription(&harness, name)?;
            }
            runner::run_session(
                &runner::RunParams {
                    harness: &harness,
                    args: &args,
                    task_agent: task_agent.as_deref(),
                    task_agent_id: task_agent_id.as_deref(),
                    agent_name: agent_name.as_deref(),
                    resume_session: resume_session.as_deref(),
                    model: model.as_deref().unwrap_or(""),
                    prompt: prompt.as_deref().unwrap_or(""),
                    system_prompt: system_prompt.as_deref().unwrap_or(""),
                    system_prompt_mode,
                    disabled_tools: &disable_tool,
                    subscription: subscription.as_deref(),
                    detach,
                },
                &config,
                &dirs,
            )
        }
        Command::Attach { session } => runner::terminal::attach(&dirs, session),
        Command::Rpc {
            session,
            method,
            params,
            follow,
        } => {
            runner::client::rpc(&dirs, session, &method, params.as_deref(), follow)?;
            Ok(0)
        }
        Command::Sessions { json } => {
            runner::client::list_sessions(&dirs, json)?;
            Ok(0)
        }
        Command::Stop {
            session,
            timeout_ms,
        } => {
            runner::client::stop(&dirs, session, timeout_ms)?;
            Ok(0)
        }
        Command::Integrate { harness, remove } => {
            runner::integrate::integrate(&harness, remove, &dirs)?;
            Ok(0)
        }
        Command::Hook { harness, event } => Ok(hookclient::run(&harness, &event)),
        Command::Script(cmd) => match cmd {
            cli::ScriptCmd::Run { file, session } => {
                runner::script::runcmd::run(&dirs, session, &file)
            }
            cli::ScriptCmd::Check { file, handler } => {
                runner::script::runcmd::check(&file, handler)
            }
            cli::ScriptCmd::Interface { out } => {
                runner::script::runcmd::write_interface(&out)?;
                Ok(0)
            }
        },
        Command::Discover(cmd) => match cmd {
            cli::DiscoverCmd::Models {
                harness,
                subscription,
                json,
            } => runner::discover::models(
                &dirs,
                cli.config.as_deref(),
                &harness,
                subscription.as_deref(),
                json,
            ),
        },
    }
}
