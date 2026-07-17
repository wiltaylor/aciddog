mod cli;
mod client;
mod commands;
mod config;
mod dirs;
mod output;

use anyhow::Result;
use clap::Parser;

use crate::client::{Client, Ctx, load_stored_token, now_unix};
use crate::output::CodedError;

fn main() {
    if let Err(error) = run() {
        eprintln!("aciddog: error: {error:#}");
        let code = error
            .downcast_ref::<CodedError>()
            .map(|c| c.code)
            .unwrap_or(output::EXIT_API);
        std::process::exit(code);
    }
}

#[tokio::main]
async fn run() -> Result<()> {
    let cli = cli::Cli::parse();
    let dirs = dirs::Dirs::resolve();
    let cfg = config::Config::load(&dirs.config_file())?;

    // URL precedence: --url / ACIDDOG_URL (clap env) > config.wcl > default.
    let url = cli
        .url
        .clone()
        .or(cfg.url.clone())
        .unwrap_or_else(|| config::DEFAULT_URL.to_string());
    let url = url.trim_end_matches('/').to_string();

    // Token precedence: --token / ACIDDOG_TOKEN (clap env) > stored login.
    // A stored token is dropped when it was minted for another URL or is past
    // its expiry — the command then runs unauthenticated (open mode works,
    // auth mode 401s with a re-login hint).
    let token = cli.token.clone().or_else(|| {
        load_stored_token(&dirs)
            .filter(|t| t.url == url)
            .filter(|t| t.expires_at == 0 || t.expires_at > now_unix())
            .map(|t| t.token)
    });

    let timeout = cli.timeout.unwrap_or(cfg.timeout_secs);
    let ctx = Ctx {
        client: Client::new(url, token, timeout)?,
        json: cli.json,
        dirs,
    };
    commands::dispatch(&ctx, cli.command).await
}
