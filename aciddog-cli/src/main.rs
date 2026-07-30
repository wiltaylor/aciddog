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
    let config_file = dirs.config_file();
    let loaded = config::Config::load(&config_file)?;
    let cfg = &loaded.cfg;

    // Anything the config file said and we ignored, said out loud — on stderr,
    // so it can never pollute a --json stdout.
    for w in &loaded.warnings {
        eprintln!("aciddog: warning: {w}");
    }

    // URL precedence: --url / ACIDDOG_URL (clap env) > config.wcl > default.
    // `url_hint` records which of the three won, so a connect failure blames
    // the right thing — a config file that set nothing usable looks exactly
    // like a bridge on the wrong port otherwise.
    let p = config_file.display();
    let (url, url_hint) = match (cli.url.clone(), cfg.url.clone()) {
        (Some(u), _) => (
            u,
            "URL from --url/ACIDDOG_URL; is aciddog-web running?".to_string(),
        ),
        (None, Some(u)) => (
            u,
            format!("URL from cli.url in {p}; is aciddog-web running?"),
        ),
        (None, None) if loaded.present => (
            config::DEFAULT_URL.to_string(),
            format!(
                "built-in default — {p} exists but sets no cli.url; \
                 CLI settings must sit inside a `cli {{ }}` block. \
                 is aciddog-web running? set --url or ACIDDOG_URL"
            ),
        ),
        (None, None) => (
            config::DEFAULT_URL.to_string(),
            format!("is aciddog-web running? set --url, ACIDDOG_URL, or cli.url in {p}"),
        ),
    };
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
        client: Client::new(url, url_hint, token, timeout)?,
        json: cli.json,
        dirs,
    };
    commands::dispatch(&ctx, cli.command).await
}
