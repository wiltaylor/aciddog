//! Settings: AI subscription manager backed by the `aciddog-subman` CLI
//! (found via `HERDR_WEB_SUBMAN_BIN`, next to the bridge, or PATH). Read
//! commands use the CLI's `--json` mode and pass output through verbatim;
//! mutations return a sanitized text tail. Same safety model as pkg.rs:
//! allowlisted providers, kebab-case account names (no leading `-`), one
//! mutex serializing mutations (subman also flocks its own store — the mutex
//! keeps web-triggered mutations from queueing on the CLI's lock).
//!
//! Interactive OAuth logins do NOT go through here — they need a real
//! terminal, so the UI opens a pane running `aciddog-subman login <provider>`
//! (see `OpenPane.subman_login` in sessions/mod.rs). The only login handled
//! over HTTP is zai's API key, piped via stdin so it never appears in argv.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

/// Providers subman manages (not the harness list: openai is the ChatGPT
/// subscription behind codex, zai has no harness at all).
pub const PROVIDERS: &[&str] = &["claude", "copilot", "openai", "zai"];

/// Usage calls hit external provider endpoints; give them longer than the
/// pkg FAST_TIMEOUT but nowhere near the slow-install budget.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const MUTATE_TIMEOUT: Duration = Duration::from_secs(30);
/// Model discovery spawns a headless harness session and drives its /model
/// picker — a couple of minutes at worst.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(180);

/// Providers whose harness has a /model picker to scrape (zai has no
/// harness). Mirrors `aciddog-subman models --discover` support.
pub const DISCOVER_PROVIDERS: &[&str] = &["claude", "openai", "copilot"];

pub type SubmanLock = Arc<tokio::sync::Mutex<()>>;

/// provider → harnesses that can run its subscriptions. Mirrors
/// aciddog-subman's `provider::harnesses()` capability map — keep the two
/// in sync.
pub const HARNESSES_FOR_PROVIDER: &[(&str, &[&str])] = &[
    ("claude", &["claude", "pi", "omp"]),
    ("copilot", &["copilot"]),
    ("openai", &["codex", "pi", "omp"]),
    ("zai", &["pi", "omp"]),
];

/// The harness whose native credential files a provider's snapshot stores
/// (drives login/import and is always kept enabled). None = the snapshot
/// itself is the source of truth (zai's API key). Mirrors subman's
/// `provider::home_harness()`.
pub fn home_harness_for(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("claude"),
        "copilot" => Some("copilot"),
        "openai" => Some("codex"),
        _ => None,
    }
}

pub fn harnesses_for_provider(provider: &str) -> &'static [&'static str] {
    HARNESSES_FOR_PROVIDER
        .iter()
        .find(|(p, _)| *p == provider)
        .map(|(_, hs)| *hs)
        .unwrap_or(&[])
}

/// The providers whose subscriptions a harness can run (derived reverse of
/// the capability map). Empty = the harness has no subscription concept.
pub fn providers_for_harness(harness: &str) -> Vec<&'static str> {
    HARNESSES_FOR_PROVIDER
        .iter()
        .filter(|(_, hs)| hs.contains(&harness))
        .map(|(p, _)| *p)
        .collect()
}

/// The provider whose HOME harness this is — the pkg sub-overlay scope
/// (claude→claude, codex→openai). pi/omp run other providers' subscriptions
/// but have no per-sub package overlays.
pub fn sub_provider(harness: &str) -> Option<&'static str> {
    HARNESSES_FOR_PROVIDER
        .iter()
        .find(|(p, _)| home_harness_for(p) == Some(harness))
        .map(|(p, _)| *p)
}

/// Split an agent-def subscription reference: `name` (provider inferred
/// from the harness) or `provider/name`. Both halves are validated.
pub fn parse_subscription_ref(s: &str) -> Result<(Option<&str>, &str), PkgError> {
    match s.split_once('/') {
        Some((provider, name)) => {
            validate_provider(provider)?;
            pkg::validate_name(name)?;
            Ok((Some(provider), name))
        }
        None => {
            pkg::validate_name(s)?;
            Ok((None, s))
        }
    }
}

/// One account's `list --json` row (None = no such account). Degrades to an
/// error the caller can turn into a save-time 400 (subman missing, CLI
/// failure).
pub async fn account_row(
    state: &AppState,
    provider: &str,
    name: &str,
) -> Result<Option<Value>, PkgError> {
    let out = run_subman(
        &state.cfg,
        &["list", provider, "--json"],
        None,
        LIST_TIMEOUT,
    )
    .await?;
    let v = pkg::json_result(out)?;
    Ok(v["accounts"].as_array().and_then(|rows| {
        rows.iter()
            .find(|r| r["name"].as_str() == Some(name))
            .cloned()
    }))
}

/// Does a subman account exist?
pub async fn account_exists(
    state: &AppState,
    provider: &str,
    name: &str,
) -> Result<bool, PkgError> {
    Ok(account_row(state, provider, name).await?.is_some())
}

/// The harnesses an account row is enabled for; a missing field (older
/// subman CLI) degrades to the provider's home harness.
pub fn row_harnesses(provider: &str, row: &Value) -> Vec<String> {
    if let Some(list) = row["harnesses"].as_array() {
        return list
            .iter()
            .filter_map(|h| h.as_str().map(str::to_string))
            .collect();
    }
    home_harness_for(provider)
        .map(|h| vec![h.to_string()])
        .unwrap_or_default()
}

fn validate_provider(s: &str) -> Result<&str, PkgError> {
    if PROVIDERS.contains(&s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "unknown provider '{s}' (expected one of: {})",
            PROVIDERS.join(", ")
        )))
    }
}

fn subman_bin(cfg: &crate::config::Config) -> Result<PathBuf, PkgError> {
    if let Some(p) = &cfg.subman_bin {
        return Ok(p.clone());
    }
    pkg::find_binary("aciddog-subman")
        .ok_or_else(|| PkgError::NotInstalled("aciddog-subman".into()))
}

/// Run aciddog-subman to completion. Args are pre-validated; `stdin_data`
/// (the zai API key) is piped so secrets never appear in argv or /proc.
///
/// This is the subman counterpart of `pkg::run_pkg_env` and nothing more:
/// resolve the binary, add the one env pair subman needs, hand the rest to
/// the shared runner. It used to be a near-verbatim fork of that runner whose
/// two error arms were byte-identical expressions and whose only real
/// difference was the stdin pipe — which `run_bin_env` now takes. The fork
/// also never applied the git-config guard (`gitcred::seal` today, an un-sealed
/// entry point #41 has since deleted at the time), so a malformed inherited
/// `GIT_CONFIG_*` set reached every subman child; folding it in closes that
/// (#18, and t-51e53d5a3f64 for what the guard is for).
async fn run_subman(
    cfg: &crate::config::Config,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<pkg::CliRun, PkgError> {
    let bin = subman_bin(cfg)?;
    // Model discovery shells back out to aciddog-run; point it at the same
    // binary agent panes use (may be off-PATH in the container).
    let env = [(
        "ACIDDOG_SUBMAN_RUN_BIN".to_string(),
        cfg.aciddog_run_bin.clone(),
    )];
    pkg::run_bin_env(&bin, args, None, timeout, &env, stdin_data).await
}

/* ------------------------------- handlers -------------------------------- */

/// GET /api/subman/accounts — all accounts with active markers.
pub async fn accounts_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = run_subman(&state.cfg, &["list", "--json"], None, LIST_TIMEOUT).await?;
    Ok(Json(pkg::json_result(out)?))
}

#[derive(Deserialize)]
pub struct UsageQ {
    #[serde(default)]
    provider: Option<String>,
    /// Report every stored account, not just the active ones (parked
    /// accounts read their snapshot tokens).
    #[serde(default)]
    all: bool,
}

/// GET /api/subman/usage[?provider=…][&all=true] — usage reports.
pub async fn usage_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<UsageQ>,
) -> Result<Json<Value>, ApiError> {
    let mut args = vec!["usage"];
    if let Some(p) = q
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_provider(p)?;
        args.push(p);
    }
    if q.all {
        args.push("--all");
    }
    args.push("--json");
    let out = run_subman(&state.cfg, &args, None, USAGE_TIMEOUT).await?;
    Ok(Json(pkg::json_result(out)?))
}

#[derive(Deserialize)]
pub struct AccountBody {
    provider: String,
    name: String,
}

pub async fn switch_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "switch").await
}

pub async fn import_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "import").await
}

pub async fn remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "remove").await
}

async fn account_mutation(
    state: &AppState,
    body: &AccountBody,
    op: &str,
) -> Result<Json<Value>, ApiError> {
    validate_provider(&body.provider)?;
    pkg::validate_name(&body.name)?;
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(
        &state.cfg,
        &[op, &body.provider, &body.name],
        None,
        MUTATE_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[derive(Deserialize)]
pub struct ModelsBody {
    provider: String,
    name: String,
    models: Vec<String>,
}

/// POST /api/subman/models — replace an account's model list (empty array
/// resets to the provider defaults).
pub async fn models_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<ModelsBody>,
) -> Result<Json<Value>, ApiError> {
    validate_provider(&body.provider)?;
    pkg::validate_name(&body.name)?;
    if body.models.len() > 32 {
        return Err(PkgError::InvalidInput("too many models (max 32)".into()).into());
    }
    let models: Vec<&str> = body.models.iter().map(|m| m.as_str().trim()).collect();
    for m in &models {
        let ok = !m.is_empty()
            && m.len() <= 128
            && !m.starts_with('-')
            && !m.chars().any(|c| c.is_control() || c.is_whitespace());
        if !ok {
            return Err(PkgError::InvalidInput(format!("invalid model '{m}'")).into());
        }
    }
    let mut args = vec!["models", &body.provider, &body.name];
    if models.is_empty() {
        args.push("--clear");
    } else {
        for m in &models {
            args.push("--set");
            args.push(m);
        }
    }
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(&state.cfg, &args, None, MUTATE_TIMEOUT).await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[derive(Deserialize)]
pub struct HarnessesBody {
    provider: String,
    name: String,
    harnesses: Vec<String>,
}

/// POST /api/subman/harnesses — replace the harnesses an account is enabled
/// for. The provider's home harness is always kept (subman enforces this
/// too); every entry must be in the provider's capability list.
pub async fn harnesses_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<HarnessesBody>,
) -> Result<Json<Value>, ApiError> {
    validate_provider(&body.provider)?;
    pkg::validate_name(&body.name)?;
    let supported = harnesses_for_provider(&body.provider);
    if supported.is_empty() {
        return Err(PkgError::InvalidInput(format!(
            "provider '{}' has no harness CLIs",
            body.provider
        ))
        .into());
    }
    if body.harnesses.len() > 8 {
        return Err(PkgError::InvalidInput("too many harnesses".into()).into());
    }
    let mut harnesses: Vec<&str> = Vec::new();
    for h in &body.harnesses {
        let h = h.as_str().trim();
        if !supported.contains(&h) {
            return Err(PkgError::InvalidInput(format!(
                "harness '{h}' does not support {} subscriptions (supported: {})",
                body.provider,
                supported.join(", ")
            ))
            .into());
        }
        if !harnesses.contains(&h) {
            harnesses.push(h);
        }
    }
    if let Some(home) = home_harness_for(&body.provider) {
        if !harnesses.contains(&home) {
            harnesses.insert(0, home);
        }
    }
    let mut args = vec!["harnesses", &body.provider, &body.name];
    if harnesses.is_empty() {
        // Empty --set means "show" to the CLI; zai (no forced home harness)
        // can genuinely reach zero enabled harnesses.
        args.push("--clear");
    }
    for h in &harnesses {
        args.push("--set");
        args.push(h);
    }
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(&state.cfg, &args, None, MUTATE_TIMEOUT).await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

/// POST /api/subman/discover_models — replace an account's model list with
/// the ones scraped from its harness's /model picker. Holds `subman_lock`
/// for the whole run: UI-triggered subman mutations queue behind a rare
/// ~3-minute action, which beats interleaving them with a live discovery.
pub async fn discover_models_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    validate_provider(&body.provider)?;
    if !DISCOVER_PROVIDERS.contains(&body.provider.as_str()) {
        return Err(PkgError::InvalidInput(format!(
            "model discovery is not supported for '{}'",
            body.provider
        ))
        .into());
    }
    pkg::validate_name(&body.name)?;
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(
        &state.cfg,
        &["models", &body.provider, &body.name, "--discover", "--json"],
        None,
        DISCOVER_TIMEOUT,
    )
    .await?;
    Ok(Json(pkg::json_result(out)?))
}

#[derive(Deserialize)]
pub struct LoginKeyBody {
    name: String,
    api_key: String,
}

/// POST /api/subman/login_key — zai only (the other providers need an
/// interactive terminal; the UI opens a login pane for those).
pub async fn login_key_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<LoginKeyBody>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&body.name)?;
    let key = body.api_key.trim();
    if key.is_empty() || key.len() > 512 || key.chars().any(|c| c.is_control()) {
        return Err(PkgError::InvalidInput("invalid API key".into()).into());
    }
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(
        &state.cfg,
        &["login", "zai", "--name", &body.name, "--api-key", "-"],
        Some(key.as_bytes()),
        MUTATE_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Subman children were the one family that never got the git-config
    /// guard: the deleted fork simply omitted it, so a `GIT_CONFIG_COUNT`
    /// inherited by the bridge and outrunning its pairs made git refuse
    /// everything `aciddog-subman` runs — and subman runs git of its own
    /// (t-51e53d5a3f64). Now that the fork is gone the guard comes with the
    /// runner, and this asserts it arrives through *this* entry point rather
    /// than trusting the fold (#18).
    ///
    /// The hazard can only be inherited here — `run_subman` injects no
    /// `GIT_CONFIG_*` pairs of its own, so unlike `pkg::run_bin_env` there is
    /// no argument to stage it on. Poisoning this process's env would redden
    /// every other test that spawns git, so the check re-runs this one test
    /// as a child under a deliberately truncated set — same shape, and same
    /// reasoning, as `selfupdate::tests::shell_repairs_a_truncated_git_config_set`.
    ///
    /// `subman_bin` points at `/bin/sh` so a real child runs without the real
    /// CLI: `run_subman` is a binary resolution over `pkg::run_bin_env`, and
    /// which binary it resolves is not what is under test. The assertion is
    /// the invariant rather than a number — what the contiguous prefix comes
    /// to depends on the env the test itself runs under.
    #[tokio::test]
    async fn subman_children_get_the_git_config_guard() {
        use aciddog_common::gitconfig;

        const MARKER: &str = "ACIDDOG_TEST_POISONED_GIT_CONFIG";
        const DECLARED: &str = "20";

        if std::env::var(MARKER).is_err() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "subman::tests::subman_children_get_the_git_config_guard",
                    "--exact",
                    "--nocapture",
                ])
                .env(MARKER, "1")
                // Declares twenty pairs and supplies none: the shape git
                // refuses, before doing any work.
                .env(gitconfig::COUNT, DECLARED)
                .status()
                .unwrap();
            assert!(
                status.success(),
                "an inherited truncated set reached a subman child unrepaired"
            );
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::Config::for_tests(&root, None);
        cfg.subman_bin = Some(PathBuf::from("/bin/sh"));

        let out = run_subman(
            &cfg,
            &["-c", &crate::pkg::tests::git_config_probe(&root)],
            None,
            Duration::from_secs(30),
        )
        .await
        .expect("run sh");
        assert!(
            out.output.status.success(),
            "git failed in the child: {}",
            String::from_utf8_lossy(&out.output.stderr)
        );
        crate::pkg::tests::assert_the_child_set_was_repaired(&root);
    }

    /// The one path in the bridge that hands a child a secret, and the reason
    /// `run_bin_env` grew a stdin pipe at all (#18). `--api-key -` is the
    /// contract: the key travels on stdin, so it never reaches argv and
    /// therefore never reaches `/proc/PID/cmdline`, which is world-readable
    /// for one's own processes and is what a `ps` in a terminal pane shows.
    ///
    /// Only a fake sibling can witness this — the assertion is about what the
    /// *child* received, and the real CLI would try to log into zai (#35).
    #[tokio::test]
    async fn the_zai_api_key_is_piped_to_the_child_rather_than_put_in_its_argv() {
        use crate::config::testing::{Answer, Siblings};

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::testing::config(&root);
        let fake = Siblings::new(&cfg).install(
            &mut cfg,
            "aciddog-subman",
            &[Answer::ok("login zai", "logged in as work")],
        );
        let harness = crate::routes::testkit::harness();
        let mut state = harness.state.clone();
        state.cfg = std::sync::Arc::new(cfg);

        let body = login_key_handler(
            AuthUser(crate::auth::Caller::User),
            State(state.clone()),
            Json(LoginKeyBody {
                name: "work".into(),
                api_key: "  sk-not-a-real-key\n".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(body.0["output"], "logged in as work");

        assert_eq!(
            fake.calls(),
            vec!["login zai --name work --api-key -".to_string()]
        );
        // Trimmed, and delivered whole: a trailing newline pasted with the key
        // would be part of the credential the CLI stores.
        assert_eq!(fake.stdin(), "sk-not-a-real-key");
        assert!(
            !fake.calls()[0].contains("sk-"),
            "the key reached argv: {:?}",
            fake.calls()
        );

        // An unusable key is refused before the child runs at all — the CLI
        // would otherwise store it and the account would fail later, at a
        // point naming neither the key nor this route.
        for (name, key) in [("work", ""), ("work", "sk-\u{7}bell"), ("-x", "sk-ok")] {
            assert!(
                login_key_handler(
                    AuthUser(crate::auth::Caller::User),
                    State(state.clone()),
                    Json(LoginKeyBody {
                        name: name.into(),
                        api_key: key.into(),
                    }),
                )
                .await
                .is_err(),
                "accepted {name:?}/{key:?}"
            );
        }
        assert_eq!(fake.calls().len(), 1, "a refused login still ran the CLI");
    }

    #[test]
    fn providers_are_allowlisted() {
        for p in PROVIDERS {
            assert!(validate_provider(p).is_ok());
        }
        assert!(validate_provider("codex").is_err()); // harness, not provider
        assert!(validate_provider("-rf").is_err());
        assert!(validate_provider("").is_err());
    }

    #[test]
    fn discover_providers_are_a_subset_without_zai() {
        for p in DISCOVER_PROVIDERS {
            assert!(PROVIDERS.contains(p), "{p} not a provider");
        }
        assert!(!DISCOVER_PROVIDERS.contains(&"zai"));
    }

    #[test]
    fn capability_map_is_consistent() {
        // Every capability-map provider is allowlisted, and every harness
        // it names is a real session harness.
        for (p, hs) in HARNESSES_FOR_PROVIDER {
            assert!(PROVIDERS.contains(p), "{p} not a provider");
            for h in *hs {
                assert!(
                    crate::sessions::HARNESSES.contains(h),
                    "{h} not a session harness"
                );
            }
        }
        // Home-harness inverse agrees with the pkg sub scope.
        for h in crate::pkg::SUB_HARNESSES {
            assert!(sub_provider(h).is_some(), "{h} lost its sub provider");
        }
        assert_eq!(sub_provider("claude"), Some("claude"));
        assert_eq!(sub_provider("codex"), Some("openai"));
        assert_eq!(sub_provider("pi"), None);
        // Reverse map: pi runs claude + openai (+ copilot) subscriptions.
        let pi = providers_for_harness("pi");
        assert!(pi.contains(&"claude") && pi.contains(&"openai"));
        assert!(providers_for_harness("nope").is_empty());
    }

    #[test]
    fn subscription_refs_parse_and_validate() {
        assert_eq!(parse_subscription_ref("work").unwrap(), (None, "work"));
        assert_eq!(
            parse_subscription_ref("claude/work").unwrap(),
            (Some("claude"), "work")
        );
        assert!(parse_subscription_ref("bogus/work").is_err());
        assert!(parse_subscription_ref("claude/-x").is_err());
        assert!(parse_subscription_ref("claude/a/b").is_err());
        assert!(parse_subscription_ref("").is_err());
    }

    #[test]
    fn row_harnesses_defaults_to_home() {
        let row = serde_json::json!({"name": "w", "harnesses": ["claude", "pi"]});
        assert_eq!(row_harnesses("claude", &row), vec!["claude", "pi"]);
        let old_row = serde_json::json!({"name": "w"});
        assert_eq!(row_harnesses("claude", &old_row), vec!["claude"]);
        assert!(row_harnesses("zai", &old_row).is_empty());
    }
}
