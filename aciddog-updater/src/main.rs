//! `aciddog-updater` — the host-side sidecar that recreates the aciddog
//! container on a new image.
//!
//! It exists so the **host docker socket never has to be mounted into the main
//! container**. Agents run in there with `--dangerously-skip-permissions`, and
//! that socket is root-equivalent on the host; handing it to them to make
//! self-update work would trade the whole host for a convenience. Instead this
//! process holds the socket, lives in the same compose project, and exposes
//! exactly five verbs over a shared unix socket:
//!
//! ```text
//! status()   what is pinned, staged and pending
//! stage(ref) authorise + pull a candidate, with the bridge's preflight verdict
//! swap()     repin the deploy .env and recreate one service
//! confirm()  the new bridge is healthy; keep it
//! rollback() restore the previous pin and recreate
//! ```
//!
//! There is no shell verb, no path argument and no compose-file argument, and
//! every `docker` invocation is built from parsed parts rather than from
//! caller-supplied text. It is boring on purpose: a component that must be
//! able to replace the thing that updates it can never require a lockstep
//! update of its own.
//!
//! Three properties are load-bearing:
//!
//! * **The repository allowlist** ([`refs`]). Running an arbitrary image as
//!   root on the host is root on the host; the socket boundary decides *who*
//!   may ask, the allowlist decides *what* may run.
//! * **The pin lives in the deploy `.env`** ([`deploy`]), so a host reboot
//!   comes back on the image that was actually verified.
//! * **The pending-swap deadline is persisted** ([`state`]). An updater
//!   restarted inside the confirmation window must still revert an
//!   unconfirmed swap, or the auto-rollback guarantee is a comment rather
//!   than a behaviour.

mod deploy;
mod refs;
mod state;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use deploy::Deploy;
use state::{Pending, Staged, State};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-updater",
    version,
    about = "Host-side sidecar that swaps the aciddog container onto a new image"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Serve the control socket (the compose service's command)
    Daemon(DaemonArgs),
    /// Print the current status as JSON and exit (host-side debugging)
    Status(DaemonArgs),
}

#[derive(clap::Args, Debug, Clone)]
struct DaemonArgs {
    /// Deploy install dir holding docker-compose.yml and .env
    #[arg(long, env = "ACIDDOG_UPDATER_DEPLOY_DIR", default_value = "/deploy")]
    deploy_dir: PathBuf,
    /// The one compose service this updater ever recreates
    #[arg(long, env = "ACIDDOG_UPDATER_SERVICE", default_value = "aciddog-web")]
    service: String,
    /// Control socket shared with the main container
    #[arg(
        long,
        env = "ACIDDOG_UPDATER_SOCKET",
        default_value = "/run/aciddog-updater/updater.sock"
    )]
    socket: PathBuf,
    /// Admin token file, written for the bridge's uid to read
    #[arg(
        long,
        env = "ACIDDOG_UPDATER_ADMIN_TOKEN_FILE",
        default_value = "/run/aciddog-updater/admin.token"
    )]
    admin_token_file: PathBuf,
    /// Persisted state (pending swap deadline, staged candidate, history)
    #[arg(
        long,
        env = "ACIDDOG_UPDATER_STATE_DIR",
        default_value = "/var/lib/aciddog-updater"
    )]
    state_dir: PathBuf,
    /// Repositories this updater will run, comma-separated
    #[arg(
        long,
        env = "ACIDDOG_UPDATER_ALLOW_REPOS",
        default_value = "ghcr.io/wiltaylor/aciddog-web",
        value_delimiter = ','
    )]
    allow_repo: Vec<String>,
    /// Seconds a swapped-in bridge has to confirm before it is reverted
    #[arg(long, env = "ACIDDOG_UPDATER_CONFIRM_SECS", default_value_t = 300)]
    confirm_secs: u64,
    /// uid that owns the socket and the admin token (the bridge's account)
    #[arg(long, env = "ACIDDOG_UPDATER_SOCKET_UID", default_value_t = 1000)]
    socket_uid: u32,
    #[arg(long, env = "ACIDDOG_UPDATER_SOCKET_GID", default_value_t = 1000)]
    socket_gid: u32,
}

struct Updater {
    deploy: Deploy,
    state_dir: PathBuf,
    allowlist: Vec<String>,
    confirm_secs: u64,
    state: tokio::sync::Mutex<State>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("aciddog_updater=info")),
        )
        .init();

    match Cli::parse().command {
        Command::Daemon(args) => serve(args).await,
        Command::Status(args) => {
            let updater = Arc::new(Updater::new(&args));
            println!("{}", serde_json::to_string_pretty(&updater.status().await)?);
            Ok(())
        }
    }
}

impl Updater {
    fn new(args: &DaemonArgs) -> Updater {
        Updater {
            deploy: Deploy {
                dir: args.deploy_dir.clone(),
                service: args.service.clone(),
            },
            state_dir: args.state_dir.clone(),
            allowlist: args.allow_repo.clone(),
            confirm_secs: args.confirm_secs,
            state: tokio::sync::Mutex::new(state::load(&args.state_dir)),
        }
    }

    fn persist(&self, state: &State) {
        if let Err(e) = state::save(&self.state_dir, state) {
            // Loud: a lost pending record is a lost auto-rollback.
            tracing::error!("could not persist updater state: {e}");
        }
    }

    async fn status(&self) -> Value {
        let state = self.state.lock().await;
        let (repository, pin) = self
            .deploy
            .current_pin()
            .unwrap_or_else(|e| ("unknown".into(), e));
        // Split the pin so the UI can show the tag and the digest separately
        // — `<tag>@sha256:…` is one opaque string to compose but two facts to
        // a human deciding whether to update.
        let running = refs::from_pin(&repository, &pin);
        json!({
            "repository": repository,
            "pin": pin,
            "running": {
                "reference": running.canonical(),
                "tag": running.tag,
                "digest": running.digest,
            },
            "previous_pin": state.previous_pin,
            "previous_repository": state.previous_repository,
            "staged": state.staged,
            "pending": state.pending,
            "allowlist": self.allowlist,
            "service": self.deploy.service,
            "deploy_dir": self.deploy.dir.display().to_string(),
            "confirm_secs": self.confirm_secs,
            "history": state.history.iter().take(20).collect::<Vec<_>>(),
        })
    }

    async fn stage(&self, params: &Value) -> Result<Value, String> {
        let reference = params["ref"]
            .as_str()
            .ok_or_else(|| "stage requires a `ref`".to_string())?;
        let actor = params["actor"].as_str().unwrap_or("unknown").to_string();
        let parsed = refs::parse(reference, &self.allowlist)?;

        if let Some(failure) = self.deploy.registry_login().await {
            tracing::warn!("registry login failed, pulling unauthenticated: {failure}");
        }
        self.deploy.pull(&parsed.canonical()).await?;
        // Resolve the digest even when a mutable tag was staged, so the audit
        // trail names the bytes rather than the label.
        let digest = match &parsed.digest {
            Some(digest) => Some(digest.clone()),
            None => self.deploy.digest_of(&parsed.canonical()).await,
        };
        let resolved = refs::ImageRef {
            digest: digest.clone(),
            ..parsed
        };

        let preflight_ok = params["preflight"]["ok"].as_bool().unwrap_or(false);
        let staged = Staged {
            image_ref: resolved.canonical(),
            repository: resolved.repository.clone(),
            pin: resolved.pin(),
            digest,
            preflight_ok,
            preflight_report: params["preflight"]["report"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            staged_at: state::now(),
            actor: actor.clone(),
        };

        let mut state = self.state.lock().await;
        state.record(
            "stage",
            &actor,
            format!(
                "{} (preflight {})",
                staged.image_ref,
                if preflight_ok { "passed" } else { "FAILED" }
            ),
        );
        state.staged = Some(staged.clone());
        self.persist(&state);
        tracing::info!(image = %staged.image_ref, preflight_ok, %actor, "staged");
        Ok(serde_json::to_value(staged).unwrap_or(Value::Null))
    }

    async fn swap(&self, params: &Value) -> Result<Value, String> {
        let run = params["run"].as_str().unwrap_or_default().to_string();
        let mut state = self.state.lock().await;
        if state.pending.is_some() {
            return Err("a swap is already pending confirmation".into());
        }
        let staged = state
            .staged
            .clone()
            .ok_or_else(|| "nothing is staged".to_string())?;
        // The gate the ticket asks for: a candidate that failed preflight can
        // never be swapped to, whatever the caller says next.
        if !staged.preflight_ok {
            return Err(format!(
                "{} did not pass preflight and will not be swapped to",
                staged.image_ref
            ));
        }
        let (previous_repository, previous_pin) = self.deploy.current_pin()?;

        self.deploy.write_pin(&staged.repository, &staged.pin)?;
        if let Err(e) = self.deploy.recreate().await {
            // Put the pin back before giving up: leaving the .env pointing at
            // an image the host is not running would come true on the next
            // reboot.
            let _ = self.deploy.write_pin(&previous_repository, &previous_pin);
            return Err(e);
        }

        let pending = Pending {
            run,
            previous_repository,
            previous_pin,
            repository: staged.repository.clone(),
            pin: staged.pin.clone(),
            swapped_at: state::now(),
            deadline: state::now() + self.confirm_secs,
            actor: staged.actor.clone(),
        };
        state.record(
            "swap",
            &staged.actor,
            format!(
                "{} -> {} (confirm within {}s)",
                pending.previous_pin, pending.pin, self.confirm_secs
            ),
        );
        state.pending = Some(pending.clone());
        state.staged = None;
        self.persist(&state);
        tracing::info!(pin = %pending.pin, "swapped; awaiting confirmation");
        Ok(serde_json::to_value(pending).unwrap_or(Value::Null))
    }

    async fn confirm(&self, params: &Value) -> Result<Value, String> {
        let mut state = self.state.lock().await;
        let pending = state
            .pending
            .clone()
            .ok_or_else(|| "no swap is awaiting confirmation".to_string())?;
        let actor = params["actor"]
            .as_str()
            .unwrap_or(&pending.actor)
            .to_string();
        state.previous_repository = Some(pending.previous_repository.clone());
        state.previous_pin = Some(pending.previous_pin.clone());
        state.pending = None;
        state.record("confirm", &actor, format!("{} confirmed", pending.pin));
        self.persist(&state);
        tracing::info!(pin = %pending.pin, "confirmed");
        Ok(json!({ "confirmed": pending.pin }))
    }

    /// Restore the previous pin. Serves both the explicit verb and the
    /// deadline timer, so an unattended revert and a requested one take
    /// exactly the same path.
    async fn rollback(&self, actor: &str, reason: &str) -> Result<Value, String> {
        let mut state = self.state.lock().await;
        let (repository, pin, from_pending) = match &state.pending {
            Some(pending) => (
                pending.previous_repository.clone(),
                pending.previous_pin.clone(),
                true,
            ),
            None => match (&state.previous_repository, &state.previous_pin) {
                (Some(repository), Some(pin)) => (repository.clone(), pin.clone(), false),
                _ => return Err("there is no previous image pin to roll back to".into()),
            },
        };
        let (current_repository, current_pin) = self.deploy.current_pin()?;
        self.deploy.write_pin(&repository, &pin)?;
        self.deploy.recreate().await?;

        if from_pending {
            // The swap never took effect, so `previous_*` — which describes
            // the last *confirmed* update — is unchanged.
            state.pending = None;
        } else {
            // A deliberate revert after confirmation: the pin we just left
            // becomes the way forward again.
            state.previous_repository = Some(current_repository);
            state.previous_pin = Some(current_pin);
        }
        state.record("rollback", actor, format!("restored {pin}: {reason}"));
        self.persist(&state);
        tracing::warn!(pin = %pin, reason, "rolled back");
        Ok(json!({ "rolled_back_to": pin }))
    }

    /// An unconfirmed swap past its deadline is reverted with no human in the
    /// loop. This is the whole point of the pending record.
    async fn expire_pending(&self) {
        let expired = {
            let state = self.state.lock().await;
            state
                .pending
                .as_ref()
                .is_some_and(|p| state::now() > p.deadline)
        };
        if !expired {
            return;
        }
        tracing::error!("a swapped-in image never confirmed — reverting");
        if let Err(e) = self
            .rollback(
                "updater",
                "the new bridge did not confirm within the deadline",
            )
            .await
        {
            tracing::error!("automatic rollback failed: {e}");
        }
    }

    async fn dispatch(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "status" => Ok(self.status().await),
            "stage" => self.stage(params).await,
            "swap" => self.swap(params).await,
            "confirm" => self.confirm(params).await,
            "rollback" => {
                let actor = params["actor"].as_str().unwrap_or("bridge");
                self.rollback(actor, "requested").await
            }
            other => Err(format!(
                "unknown method {other:?} — the updater exposes status, stage, \
                 swap, confirm and rollback, and nothing else"
            )),
        }
    }
}

/* --------------------------------- server -------------------------------- */

async fn serve(args: DaemonArgs) -> Result<()> {
    std::fs::create_dir_all(&args.state_dir)
        .with_context(|| format!("create {}", args.state_dir.display()))?;
    if let Some(parent) = args.socket.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let token = mint_token().context("mint the admin token")?;
    write_token(
        &args.admin_token_file,
        &token,
        args.socket_uid,
        args.socket_gid,
    )?;

    // A stale socket from an unclean stop would make bind fail; the path is
    // ours by construction.
    let _ = std::fs::remove_file(&args.socket);
    let listener = UnixListener::bind(&args.socket)
        .with_context(|| format!("bind {}", args.socket.display()))?;
    std::fs::set_permissions(&args.socket, std::fs::Permissions::from_mode(0o660))
        .with_context(|| format!("chmod {}", args.socket.display()))?;
    chown(&args.socket, args.socket_uid, args.socket_gid)?;

    let updater = Arc::new(Updater::new(&args));
    tracing::info!(
        socket = %args.socket.display(),
        deploy = %args.deploy_dir.display(),
        service = %args.service,
        allow = %args.allow_repo.join(", "),
        "aciddog-updater ready"
    );

    // The deadline timer runs regardless of whether anyone is connected: an
    // unconfirmed swap must revert even if the main container never comes up.
    {
        let updater = updater.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tick.tick().await;
                updater.expire_pending().await;
            }
        });
    }

    loop {
        let (stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!("accept: {e}");
                continue;
            }
        };
        let updater = updater.clone();
        let token = token.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(stream, updater, token).await {
                tracing::warn!("connection: {e}");
            }
        });
    }
}

/// One NDJSON JSON-RPC request per connection, mirroring the memory and
/// remote-control daemons.
async fn handle(stream: UnixStream, updater: Arc<Updater>, token: String) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read);
    // A connection that never sends a request must not hold a task forever.
    tokio::time::timeout(Duration::from_secs(30), reader.read_line(&mut line)).await??;
    if line.trim().is_empty() {
        return Ok(());
    }
    let request: Value = match serde_json::from_str(&line) {
        Ok(request) => request,
        Err(e) => {
            let _ = respond(&mut write, &Value::Null, Err(format!("bad request: {e}"))).await;
            return Ok(());
        }
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let presented = request["auth"].as_str().unwrap_or_default();
    if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
        // Say nothing about the token itself.
        let _ = respond(&mut write, &id, Err("unauthorized".into())).await;
        return Ok(());
    }
    let method = request["method"].as_str().unwrap_or_default().to_string();
    let params = request.get("params").cloned().unwrap_or(json!({}));
    let result = updater.dispatch(&method, &params).await;
    respond(&mut write, &id, result).await
}

async fn respond(
    write: &mut (impl AsyncWriteExt + Unpin),
    id: &Value,
    result: Result<Value, String>,
) -> Result<()> {
    let body = match result {
        Ok(value) => json!({"jsonrpc": "2.0", "id": id, "result": value}),
        Err(message) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": message}})
        }
    };
    write.write_all(format!("{body}\n").as_bytes()).await?;
    write.flush().await?;
    Ok(())
}

/// 32 bytes from the kernel CSPRNG, hex. No clock-derived fallback: a
/// guessable token is worse than a refused start.
fn mint_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The token is readable only by the account the bridge runs as — the same
/// `admin.token` shape the other daemons use. It is *additional* to the
/// repository allowlist, never a substitute for it: a token is only a lock on
/// who may ask, and inside the main container an agent shares the bridge's
/// uid.
fn write_token(path: &std::path::Path, token: &str, uid: u32, gid: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(path);
    std::fs::write(path, format!("{token}\n"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    chown(path, uid, gid)
}

fn chown(path: &std::path::Path, uid: u32, gid: u32) -> Result<()> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .with_context(|| format!("path {} is not representable", path.display()))?;
    // SAFETY: `c_path` is a valid NUL-terminated string for the call's
    // duration; chown takes no ownership.
    let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
    if rc != 0 {
        anyhow::bail!(
            "chown {} to {uid}:{gid}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updater_at(dir: &std::path::Path) -> Updater {
        Updater {
            deploy: Deploy {
                dir: dir.to_path_buf(),
                service: "aciddog-web".into(),
            },
            state_dir: dir.join("state"),
            allowlist: vec!["ghcr.io/wiltaylor/aciddog-web".into()],
            confirm_secs: 300,
            state: tokio::sync::Mutex::new(State::default()),
        }
    }

    fn seed_env(dir: &std::path::Path) {
        std::fs::write(
            dir.join(".env"),
            "ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\nACIDDOG_IMAGE_TAG=old\n",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn the_verb_set_is_closed() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        for method in ["exec", "run", "shell", "compose", "down", ""] {
            let error = updater.dispatch(method, &json!({})).await.unwrap_err();
            assert!(error.contains("unknown method"), "{method}: {error}");
        }
        // `status` needs nothing but the deploy dir, so it proves the
        // dispatcher does reach the real verbs.
        assert!(updater.dispatch("status", &json!({})).await.is_ok());
    }

    /// The preflight gate: a candidate that failed preflight is not swappable,
    /// no matter what the caller sends afterwards.
    #[tokio::test]
    async fn a_failed_preflight_candidate_cannot_be_swapped_to() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        {
            let mut state = updater.state.lock().await;
            state.staged = Some(Staged {
                image_ref: "ghcr.io/wiltaylor/aciddog-web:bad".into(),
                repository: "ghcr.io/wiltaylor/aciddog-web".into(),
                pin: "bad".into(),
                digest: None,
                preflight_ok: false,
                preflight_report: "FAIL bridge answers /api/health".into(),
                staged_at: 0,
                actor: "user".into(),
            });
        }
        let error = updater.swap(&json!({"run": "up-1"})).await.unwrap_err();
        assert!(error.contains("did not pass preflight"), "{error}");
        // …and the .env was not touched.
        assert_eq!(updater.deploy.current_pin().unwrap().1, "old".to_string());
    }

    #[tokio::test]
    async fn swapping_with_nothing_staged_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        assert!(
            updater
                .swap(&json!({}))
                .await
                .unwrap_err()
                .contains("nothing is staged")
        );
    }

    #[tokio::test]
    async fn rollback_without_a_previous_pin_is_refused_rather_than_guessed() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        let error = updater.rollback("user", "requested").await.unwrap_err();
        assert!(error.contains("no previous image pin"), "{error}");
    }

    /// Confirming promotes the pending swap's predecessor into the rollback
    /// handle; without that, a confirmed update could never be reverted.
    #[tokio::test]
    async fn confirming_promotes_the_rollback_handle() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        {
            let mut state = updater.state.lock().await;
            state.pending = Some(Pending {
                run: "up-1".into(),
                previous_repository: "ghcr.io/wiltaylor/aciddog-web".into(),
                previous_pin: "old".into(),
                repository: "ghcr.io/wiltaylor/aciddog-web".into(),
                pin: "new".into(),
                swapped_at: 1,
                deadline: 2,
                actor: "user".into(),
            });
        }
        updater.confirm(&json!({})).await.unwrap();
        let state = updater.state.lock().await;
        assert!(state.pending.is_none());
        assert_eq!(state.previous_pin.as_deref(), Some("old"));
        // Confirming twice is a caller error, not a silent no-op.
        drop(state);
        assert!(updater.confirm(&json!({})).await.is_err());
    }

    #[tokio::test]
    async fn staging_refuses_a_reference_outside_the_allowlist_before_pulling() {
        let temp = tempfile::tempdir().unwrap();
        seed_env(temp.path());
        let updater = updater_at(temp.path());
        let error = updater
            .stage(&json!({"ref": "docker.io/evil/pwn:latest", "preflight": {"ok": true}}))
            .await
            .unwrap_err();
        assert!(error.contains("allowlist"), "{error}");
        assert!(updater.state.lock().await.staged.is_none());
    }

    #[test]
    fn token_comparison_is_length_safe() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn minted_tokens_are_long_and_distinct() {
        let a = mint_token().unwrap();
        let b = mint_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
