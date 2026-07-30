//! aciddog-task integration: register this session as an agent in the task
//! daemon, then drive the agent when it idles — deliver unread mailbox
//! messages into the PTY, and nudge it to continue/complete its assigned
//! task. Entirely optional: without an identity (env, flag or config) the
//! module is inert, and a missing daemon never affects the session.
//!
//! Identity priority: `--task-agent-id <id>` (a known agent id, e.g. on
//! reconnect) > `--task-agent <name>` > config `runner.task`. All three are
//! flags or config — never the environment. `ACIDDOG_TASK_AGENT` and
//! `ACIDDOG_TASK_TASK` are **output only**: a session exports them so the
//! `aciddog-task` CLI inside its harness knows who it is, and every process
//! the agent starts inherits them, so honouring them as *input* let any such
//! process register as that agent, take its mail and nudge its card
//! (t-4593a4d222d6). A session with neither flag nor configured name gets no
//! activation at all and this module stays inert.
//!
//! The optional `ACIDDOG_TASK_WORKSPACE` env (set by the web bridge when
//! spawning workspace agents) scopes the registration to that workspace's
//! board, and `ACIDDOG_TASK_TASK` still names the card — but only for a session
//! that brought a registration name of its own.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, watch};

use super::keys;
use super::state::{AgentState, StateSignal, StateSnapshot};
use crate::config::TaskConfig;

/// Minimum continuous idle time before we type anything.
const IDLE_SETTLE: Duration = Duration::from_secs(3);
/// Minimum gap between mail deliveries (mail is content, not a nag — the gap
/// only prevents rapid-fire injections while a TUI is redrawing).
const MAIL_GATE: Duration = Duration::from_secs(10);
/// Periodic re-check while connected (covers missed events; local socket
/// polling is cheap).
const POLL_TICK: Duration = Duration::from_secs(5);
/// How long to wait before retrying a daemon that isn't running.
const RETRY_DAEMON: Duration = Duration::from_secs(60);

/// Where the aciddog-task daemon listens. Mirrors `aciddog-task/src/dirs.rs`:
/// `$ACIDDOG_TASK_SOCKET`, else `$ACIDDOG_TASK_RUNTIME_DIR`, else
/// `$XDG_RUNTIME_DIR/aciddog-task`, else `/tmp/aciddog-task-<uid>`.
pub fn daemon_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("ACIDDOG_TASK_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let dir =
        if let Some(d) = std::env::var_os("ACIDDOG_TASK_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            PathBuf::from(d)
        } else {
            match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
                Some(d) => PathBuf::from(d).join("aciddog-task"),
                None => PathBuf::from(format!("/tmp/aciddog-task-{}", unsafe { libc::getuid() })),
            }
        };
    dir.join("daemon.sock")
}

/// Resolved task-integration identity for this session.
#[derive(Debug, Clone)]
pub struct Activation {
    /// Known agent id (reconnect identity), from `--task-agent-id` alone.
    /// Never from `ACIDDOG_TASK_AGENT` — see the module doc.
    pub env_id: Option<String>,
    /// Persistent registration name (flag or config).
    pub name: Option<String>,
    /// Workspace (board) this agent belongs to.
    pub workspace: Option<String>,
    /// Present only for instances launched from a ticket assignment.
    pub task: Option<String>,
    pub mail_worker: bool,
    /// Agent-*definition* name this session answers as in chat. Chat has its
    /// own delivery channel keyed by definition name, so this is set
    /// independently of any task identity.
    pub chat_agent: Option<String>,
    /// The single chat a dedicated instance serves. `Some` means this session
    /// is chat-only: it never registers with the daemon, never reads mail and
    /// never picks up a ticket, so chat can't stall behind that work. `None`
    /// with a `chat_agent` set is a standing (pinned) instance, which polls
    /// every chat its definition takes part in.
    pub chat_only: Option<String>,
    pub nudge_interval: Duration,
    pub max_nudges: u32,
}

/// The environment `activation()` reads alongside the identity flags. Split out
/// so tests can supply one explicitly instead of mutating process-global state.
///
/// Deliberately has no `agent` field: `ACIDDOG_TASK_AGENT` is a session's
/// *output*, and reading it back is the impersonation this module no longer
/// allows (see the module doc).
#[derive(Debug, Clone, Default)]
pub struct TaskEnv {
    /// `ACIDDOG_TASK_TASK`
    pub task: Option<String>,
    /// `ACIDDOG_TASK_WORKSPACE`
    pub workspace: Option<String>,
    /// `ACIDDOG_CHAT_AGENT`
    pub chat_agent: Option<String>,
    /// `ACIDDOG_CHAT_ID`
    pub chat_only: Option<String>,
    /// `ACIDDOG_MAIL_WORKER == "1"`
    pub mail_worker: bool,
}

impl TaskEnv {
    /// Read the identity variables from the process environment. An empty
    /// string counts as unset for the string variables; `mail_worker` is an
    /// exact `"1"` match instead.
    pub fn from_process() -> Self {
        let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
        Self {
            task: env("ACIDDOG_TASK_TASK"),
            workspace: env("ACIDDOG_TASK_WORKSPACE"),
            chat_agent: env("ACIDDOG_CHAT_AGENT"),
            chat_only: env("ACIDDOG_CHAT_ID"),
            mail_worker: std::env::var("ACIDDOG_MAIL_WORKER").is_ok_and(|value| value == "1"),
        }
    }
}

/// Resolve this session's task identity from `--task-agent <name>`,
/// `--task-agent-id <id>` and the config.
pub fn activation(
    flag: Option<&str>,
    id_flag: Option<&str>,
    cfg: &TaskConfig,
) -> Option<Activation> {
    activation_in(flag, id_flag, cfg, &TaskEnv::from_process())
}

fn activation_in(
    flag: Option<&str>,
    id_flag: Option<&str>,
    cfg: &TaskConfig,
    env: &TaskEnv,
) -> Option<Activation> {
    let workspace = env.workspace.clone();
    let chat_agent = env.chat_agent.clone();
    let chat_only = env.chat_only.clone();
    let nudge_interval = Duration::from_millis(cfg.nudge_interval_ms);
    // A dedicated chat instance has no task identity at all — deliberately,
    // so ticket and mail work never queue ahead of a waiting human.
    if chat_only.is_some() {
        return Some(Activation {
            env_id: None,
            name: None,
            workspace,
            task: None,
            mail_worker: false,
            chat_agent,
            chat_only,
            nudge_interval,
            max_nudges: cfg.max_nudges,
        });
    }
    let env_id = id_flag.map(str::to_owned);
    let mail_worker = env.mail_worker;
    let name = flag.map(str::to_owned).or_else(|| {
        if cfg.enabled {
            cfg.agent_name.clone()
        } else {
            None
        }
    });
    if env_id.is_none() && name.is_none() {
        return None;
    }
    // `ACIDDOG_TASK_TASK` names a card, and a session with no registration name
    // of its own — neither `--task-agent` nor a configured one — is not the
    // session that card was spawned for. It re-announces an existing record by
    // id (`--task-agent-id`, how a mail worker reaches its definition's
    // mailbox), which is not a claim on a ticket: claiming the card, attaching
    // a chat log to the worklog and nudging on the card all belong to the
    // process the bridge spawned for it, which registers by its own unique
    // name (t-5fc2a90076df).
    let task = if name.is_some() {
        env.task.clone()
    } else {
        None
    };
    Some(Activation {
        env_id,
        name,
        workspace,
        task,
        mail_worker,
        chat_agent,
        chat_only: None,
        nudge_interval,
        max_nudges: cfg.max_nudges,
    })
}

fn register_params(act: &Activation, meta: &SessionMeta) -> Value {
    let mut params = json!({
        "harness": meta.harness,
        "cwd": meta.cwd,
        "run_pid": meta.run_pid,
        "run_socket": meta.run_socket,
    });
    if let Some(definition) = &meta.definition {
        params["definition"] = json!(definition);
    }
    if let Some(ws) = &act.workspace {
        params["workspace"] = json!(ws);
    }
    if let Some(task) = &act.task {
        params["task"] = json!(task);
    }
    // The id resolves the record (so a rename cannot fork a duplicate), and the
    // name says this session has one of its own. Both together, when both are
    // known: an *id alone* is a claim only that agent's own session can make,
    // and the daemon refuses one while the incumbent is live
    // (t-4593a4d222d6) — a named session's reconnect must not look like that.
    if let Some(id) = &act.env_id {
        params["id"] = json!(id);
    }
    if let Some(name) = &act.name {
        params["name"] = json!(name);
    }
    params
}

/// Session facts sent along with registration.
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub harness: String,
    pub cwd: String,
    pub run_pid: u32,
    pub run_socket: String,
    pub definition: Option<String>,
}

/// What one pre-spawn `agent.register` produced. `Refused` and `Unreachable`
/// are not interchangeable: an unreachable daemon says nothing about this
/// session's claim, while a refusal is the daemon's verdict *on* that claim.
enum Registered {
    Ok(String),
    /// The daemon answered with an error — e.g. this agent id already has a
    /// live session of its own (`rpc.rs`, `agent.register`).
    Refused(String),
    /// No answer at all: daemon down, socket gone, connection dropped.
    Unreachable(anyhow::Error),
}

fn register_once(act: &Activation, meta: &SessionMeta) -> Registered {
    let answer = (|| -> anyhow::Result<Registered> {
        let stream = std::os::unix::net::UnixStream::connect(daemon_socket())?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut writer = stream.try_clone()?;
        writeln!(
            writer,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "agent.register",
                   "params": register_params(act, meta)})
        )?;
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                anyhow::bail!("daemon closed the connection");
            }
            let v: Value = serde_json::from_str(&line)?;
            if v.get("id").and_then(Value::as_u64) != Some(1) {
                continue;
            }
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                return Ok(Registered::Refused(err.to_string()));
            }
            return v
                .pointer("/result/agent/id")
                .and_then(Value::as_str)
                .map(|id| Registered::Ok(id.to_owned()))
                .ok_or_else(|| anyhow::anyhow!("register result missing agent id"));
        }
    })();
    answer.unwrap_or_else(Registered::Unreachable)
}

/// Best-effort blocking registration before the harness spawns, so the
/// resolved agent id can be injected into the harness env (the CLI identity).
/// Returns the agent id.
///
/// An unreachable daemon falls back to the id this session was given, so a
/// reconnecting session still knows who it is while the bridge task retries.
/// A *refused* registration must not: the daemon has just said this session may
/// not present that identity, and handing it to the harness anyway would give
/// the `aciddog-task` CLI inside it the very badge that was denied.
pub fn register_blocking(act: &Activation, meta: &SessionMeta) -> Option<String> {
    match register_once(act, meta) {
        Registered::Ok(id) => Some(id),
        Registered::Refused(refusal) => {
            tracing::warn!(
                agent = ?act.env_id, name = ?act.name,
                "task daemon refused this session's registration: {refusal}"
            );
            None
        }
        Registered::Unreachable(e) => {
            tracing::info!("task daemon not reachable at launch: {e:#}");
            if act.task.is_some() {
                None
            } else {
                act.env_id.clone()
            }
        }
    }
}

/// Best-effort conditional ticket release used before a task-owned runner exits.
pub fn release_task_blocking(agent_id: &str, task_id: &str) {
    let _ = blocking_notify(
        "agent.release_task",
        json!({"id": agent_id, "task": task_id}),
    );
}

/// Drop a stale recorded session id: a resumed session that died almost
/// immediately most likely hit a deleted native session ("session not
/// found") — clearing the mapping lets the next spawn start fresh instead
/// of failing forever.
pub fn clear_task_session_blocking(task_id: &str, definition: &str) {
    let _ = blocking_notify(
        "task.session.set",
        json!({"id": task_id, "definition": definition, "session_id": ""}),
    );
}

/// Attach this session's chat log to its ticket. `agent`/`run_pid` identify
/// the caller: the daemon drops the call when that agent's record points at a
/// different session, so nothing holding a borrowed agent id can pile its own
/// chat logs onto someone else's ticket. Ordering works out — this runs after
/// `register_blocking`, so the record already holds this session's pid.
pub fn attach_chat_log_blocking(task_id: &str, log_id: &str, agent: Option<&str>, run_pid: u32) {
    let mut params = json!({
        "id": task_id,
        "author": "system",
        "text": "Agent chat session",
        "log_id": log_id,
    });
    if let Some(agent) = agent {
        params["agent"] = json!(agent);
        params["run_pid"] = json!(run_pid);
    }
    let _ = blocking_notify("task.worklog.attach_chat", params);
}

/// The daemon-side teardown a session performs when it ends: the agent id to
/// deregister, and the ticket to release first. `None` when this session was
/// handed an existing identity — a session launched under a known agent id
/// (`env_id`, from `--task-agent-id`) does not own that record, so it must
/// neither release that agent's ticket nor flip it Offline (which also clears
/// its route). Both the normal exit path and the PTY-spawn-failure path go
/// through here so the two cannot drift apart.
pub fn exit_teardown<'a>(
    act: Option<&'a Activation>,
    agent_id: Option<&'a str>,
) -> Option<(&'a str, Option<&'a str>)> {
    let (act, id) = (act?, agent_id?);
    if act.env_id.is_some() {
        return None;
    }
    Some((id, act.task.as_deref()))
}

fn blocking_notify(method: &str, params: Value) -> anyhow::Result<()> {
    let stream = std::os::unix::net::UnixStream::connect(daemon_socket())?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut writer = stream;
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    )?;
    Ok(())
}

/// Best-effort deregistration on session exit (persistent registrations only;
/// the daemon owns ephemeral lifecycles).
pub fn deregister_blocking(agent_id: &str) {
    let _ = (|| -> anyhow::Result<()> {
        let stream = std::os::unix::net::UnixStream::connect(daemon_socket())?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut writer = stream.try_clone()?;
        writeln!(
            writer,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "agent.deregister",
                   "params": {"id": agent_id}})
        )?;
        Ok(())
    })();
}

/// Everything the long-running bridge task needs from the session.
pub struct Bridge {
    pub activation: Activation,
    /// Agent id when already known (env or pre-spawn registration).
    pub agent_id: Option<String>,
    pub meta: SessionMeta,
    pub state_rx: watch::Receiver<StateSnapshot>,
    pub exited_rx: watch::Receiver<Option<i32>>,
    pub pty_writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub signals_tx: mpsc::Sender<StateSignal>,
    /// The harness's own session id, once a hook payload reveals it (see
    /// SessionShared::native_session). Recorded on the assigned task so a
    /// later spawn of the same definition can resume the session.
    pub native_session: Arc<Mutex<Option<String>>>,
}

struct DaemonConn {
    lines: Lines<BufReader<OwnedReadHalf>>,
    // Keep the write half open or the daemon sees EOF and drops us.
    _writer: OwnedWriteHalf,
    agent_id: String,
}

/// Registration + event subscription + the idle driver. Reconnects with a
/// long retry when the daemon is away; exits with the session.
pub async fn run(mut bridge: Bridge) {
    if bridge.activation.chat_only.is_some() {
        return run_chat_only(bridge).await;
    }
    let socket = daemon_socket();
    let mut warned = false;
    let mut driver = Driver::new(&bridge);
    'outer: loop {
        if session_exited(&bridge.exited_rx) {
            break;
        }
        let conn = match connect_register_subscribe(&socket, &bridge).await {
            Ok(conn) => {
                warned = false;
                conn
            }
            Err(e) => {
                if !warned {
                    tracing::info!("task daemon unavailable ({e:#}); will keep retrying");
                    warned = true;
                }
                if wait_or_exit(&mut bridge.exited_rx, RETRY_DAEMON).await {
                    break;
                }
                continue;
            }
        };
        let agent_id = conn.agent_id.clone();
        bridge.agent_id = Some(agent_id.clone());
        tracing::info!(agent = %agent_id, "registered with task daemon");
        let mut lines = conn.lines;
        let mut tick = tokio::time::interval(POLL_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut session_reported = false;
        loop {
            // Attach the harness's own session id to the assigned task once
            // a hook payload reveals it — the resume key for hand-backs.
            if !session_reported
                && let (Some(task), Some(definition)) =
                    (&bridge.activation.task, &bridge.meta.definition)
            {
                let native = bridge.native_session.lock().unwrap().clone();
                if let Some(session_id) = native {
                    match call_once(
                        &socket,
                        "task.session.set",
                        json!({"id": task, "definition": definition, "session_id": session_id}),
                    )
                    .await
                    {
                        Ok(_) => session_reported = true,
                        Err(e) => tracing::debug!("task.session.set failed: {e:#}"),
                    }
                }
            }
            let mut wake = false;
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => wake = is_my_mail_event(&l, &agent_id),
                    Ok(None) | Err(_) => continue 'outer, // reconnect
                },
                res = bridge.state_rx.changed() => {
                    if res.is_err() {
                        break 'outer;
                    }
                    driver.on_state_change(bridge.state_rx.borrow().state);
                }
                _ = tick.tick() => wake = true,
                _ = bridge.exited_rx.changed() => {
                    if session_exited(&bridge.exited_rx) {
                        break 'outer;
                    }
                }
            }
            if wake {
                driver.drive(&socket, Some(&agent_id), &bridge).await;
            }
        }
    }
}

/// A dedicated chat instance: no registration, no mail, no tickets — just the
/// chat cursor for its one channel. Nothing here needs a persistent daemon
/// connection, so a daemon restart costs at most one poll interval.
async fn run_chat_only(mut bridge: Bridge) {
    let socket = daemon_socket();
    let mut driver = Driver::new(&bridge);
    let mut tick = tokio::time::interval(POLL_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if session_exited(&bridge.exited_rx) {
            return;
        }
        let mut wake = false;
        tokio::select! {
            res = bridge.state_rx.changed() => {
                if res.is_err() {
                    return;
                }
                driver.on_state_change(bridge.state_rx.borrow().state);
            }
            _ = tick.tick() => wake = true,
            _ = bridge.exited_rx.changed() => {
                if session_exited(&bridge.exited_rx) {
                    return;
                }
            }
        }
        if wake {
            driver.drive(&socket, None, &bridge).await;
        }
    }
}

fn session_exited(exited_rx: &watch::Receiver<Option<i32>>) -> bool {
    exited_rx.borrow().is_some()
}

/// Sleep for `dur`, returning early (true) if the session exits.
async fn wait_or_exit(exited_rx: &mut watch::Receiver<Option<i32>>, dur: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => session_exited(exited_rx),
        _ = exited_rx.changed() => session_exited(exited_rx),
    }
}

async fn connect_register_subscribe(
    socket: &PathBuf,
    bridge: &Bridge,
) -> anyhow::Result<DaemonConn> {
    let act = refreshed_activation(bridge);
    let stream = UnixStream::connect(socket).await?;
    let (read_half, mut write_half) = stream.into_split();
    let register = json!({"jsonrpc": "2.0", "id": 1, "method": "agent.register",
                          "params": register_params(&act, &bridge.meta)});
    let subscribe = json!({"jsonrpc": "2.0", "id": 2, "method": "subscribe", "params": {}});
    write_half
        .write_all(format!("{register}\n{subscribe}\n").as_bytes())
        .await?;

    let mut lines = BufReader::new(read_half).lines();
    let mut agent_id = None;
    let mut subscribed = false;
    let handshake = async {
        while let Some(line) = lines.next_line().await? {
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            match v.get("id").and_then(Value::as_u64) {
                Some(1) => {
                    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                        anyhow::bail!("register failed: {err}");
                    }
                    agent_id = v
                        .pointer("/result/agent/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                Some(2) => subscribed = true,
                _ => {} // event notification — fine to drop during handshake
            }
            if agent_id.is_some() && subscribed {
                break;
            }
        }
        anyhow::Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), handshake)
        .await
        .map_err(|_| anyhow::anyhow!("handshake timed out"))??;
    let agent_id = agent_id.ok_or_else(|| anyhow::anyhow!("register returned no agent id"))?;
    Ok(DaemonConn {
        lines,
        _writer: write_half,
        agent_id,
    })
}

/// Re-registration after the first success should reuse the known id, so a
/// rename or daemon restart doesn't create a duplicate agent.
fn refreshed_activation(bridge: &Bridge) -> Activation {
    let mut act = bridge.activation.clone();
    if act.env_id.is_none() {
        act.env_id = bridge.agent_id.clone();
    }
    act
}

fn is_my_mail_event(line: &str, agent_id: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    v.get("method").and_then(Value::as_str) == Some("event")
        && v.pointer("/params/kind").and_then(Value::as_str) == Some("message.sent")
        && v.pointer("/params/payload/message/to")
            .and_then(Value::as_str)
            == Some(agent_id)
}

/// One RPC over a fresh short-lived connection.
async fn call_once(socket: &PathBuf, method: &str, params: Value) -> anyhow::Result<Value> {
    let work = async {
        let stream = UnixStream::connect(socket).await?;
        let (read_half, mut write_half) = stream.into_split();
        write_half
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
                )
                .as_bytes(),
            )
            .await?;
        let mut lines = BufReader::new(read_half).lines();
        while let Some(line) = lines.next_line().await? {
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("id").and_then(Value::as_u64) != Some(1) {
                continue;
            }
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                anyhow::bail!("{method} failed: {err}");
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
        anyhow::bail!("daemon closed the connection")
    };
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .map_err(|_| anyhow::anyhow!("{method} timed out"))?
}

/// The idle-driver state machine: settle debounce, injection gates and the
/// consecutive-nudge cap.
struct Driver {
    last_state_change: tokio::time::Instant,
    last_injection: Option<tokio::time::Instant>,
    nudge_count: u32,
    nudge_interval: Duration,
    max_nudges: u32,
    mail_worker: bool,
    in_flight: Option<InFlight>,
}

/// An injected message awaiting completion. It stays undelivered until the
/// harness has accepted the prompt, worked and returned idle, so a session
/// that dies mid-flight is safely redelivered by its replacement.
struct InFlight {
    ack: Ack,
    saw_working: bool,
}

enum Ack {
    Mail { id: String },
    Chat { chat: String, message: String },
}

impl Driver {
    fn new(bridge: &Bridge) -> Driver {
        Driver {
            last_state_change: tokio::time::Instant::now(),
            last_injection: None,
            nudge_count: 0,
            nudge_interval: bridge.activation.nudge_interval,
            max_nudges: bridge.activation.max_nudges,
            mail_worker: bridge.activation.mail_worker,
            in_flight: None,
        }
    }

    fn on_state_change(&mut self, state: AgentState) {
        self.last_state_change = tokio::time::Instant::now();
        if state != AgentState::Idle {
            // The agent went back to work — the nudge (or message) landed.
            self.nudge_count = 0;
            if let Some(flight) = &mut self.in_flight {
                flight.saw_working = true;
            }
        }
    }

    fn gate_passed(&self, gate: Duration) -> bool {
        self.last_injection.is_none_or(|t| t.elapsed() >= gate)
    }

    async fn drive(&mut self, socket: &PathBuf, agent_id: Option<&str>, bridge: &Bridge) {
        if bridge.state_rx.borrow().state != AgentState::Idle {
            return;
        }
        if self.last_state_change.elapsed() < IDLE_SETTLE {
            return; // let the tick re-check once settled
        }

        // A message stays undelivered until the harness has accepted its
        // prompt, worked, and returned idle. If the session dies before this
        // point it is safely redelivered by the replacement instance.
        if let Some(flight) = &self.in_flight {
            if !flight.saw_working {
                return;
            }
            let acked = match &flight.ack {
                Ack::Mail { id } => call_once(socket, "mail.ack", json!({"ids": [id]})).await,
                Ack::Chat { chat, message } => {
                    let participant = bridge.activation.chat_agent.clone().unwrap_or_default();
                    call_once(
                        socket,
                        "chat.ack",
                        json!({"chat": chat, "participant": participant, "message": message}),
                    )
                    .await
                }
            };
            if let Err(e) = acked {
                tracing::warn!("ack failed: {e:#}");
                return;
            }
            self.in_flight = None;
        }

        // 1. Chat first: a person is waiting on the other end, and chat rides
        //    its own cursor rather than the mailbox, so it is never blocked
        //    by this session's mail or ticket work.
        if self.drive_chat(socket, bridge).await {
            return;
        }

        // Everything below is mailbox/ticket work, which needs a registered
        // task identity. A dedicated chat instance has none by design.
        let Some(agent_id) = agent_id else {
            return;
        };

        // 2. Unread mail is delivered next (and always resets the nudge cap).
        let mail = call_once(
            socket,
            "mail.list",
            json!({"mailbox": agent_id, "unread_only": true}),
        )
        .await;
        let messages: Vec<Value> = match &mail {
            Ok(v) => v["messages"].as_array().cloned().unwrap_or_default(),
            Err(e) => {
                tracing::debug!("mail.list failed: {e:#}");
                return;
            }
        };
        if let Some(message) = messages.first() {
            if !self.gate_passed(MAIL_GATE) {
                return;
            }
            if self
                .inject(bridge, &format_mail_prompt(std::slice::from_ref(message)))
                .await
            {
                if let Some(id) = message["id"].as_str() {
                    self.in_flight = Some(InFlight {
                        ack: Ack::Mail { id: id.to_string() },
                        // Submission itself begins the work cycle. Native
                        // hooks normally report Working as well, but simple
                        // harnesses may accept and finish between snapshots;
                        // a later settled Idle observation is still a valid
                        // completion boundary.
                        saw_working: true,
                    });
                }
                self.last_injection = Some(tokio::time::Instant::now());
                self.nudge_count = 0;
            }
            return;
        }

        if self.mail_worker {
            tracing::info!(agent = %agent_id, "mailbox drained; stopping mail worker");
            unsafe { libc::kill(bridge.meta.run_pid as libc::pid_t, libc::SIGTERM) };
            return;
        }

        // 2. Otherwise find the assigned open task.
        let Ok(tasks) = call_once(socket, "task.list", json!({"assignee": agent_id})).await else {
            return;
        };
        // Classify each assigned task against its board's columns (the
        // rightmost column is the done column). Columns are board-scoped, so
        // resolve them per task board (an agent's tasks are effectively on
        // one board — this is one extra RPC per nudge).
        let mut open: Option<(Value, Vec<Value>)> = None;
        let mut waiting = false;
        for task in tasks["tasks"].as_array().cloned().unwrap_or_default() {
            let Some(board) = task["board"].as_str() else {
                continue;
            };
            let Ok(columns) = call_once(socket, "column.list", json!({"board": board})).await
            else {
                return;
            };
            let columns = columns["columns"].as_array().cloned().unwrap_or_default();
            match classify_task(&task, &columns) {
                TaskState::Open => {
                    open = Some((task, columns));
                    break;
                }
                TaskState::Waiting => waiting = true,
                TaskState::Done => {}
            }
        }
        let Some((task, columns)) = open else {
            // A blocked or queued card can't be nudged, but it still belongs
            // to this instance: stay alive so the wake-up mail (answered
            // questions, freed WIP slot) has a live session to land in.
            if waiting {
                return;
            }
            if let Some(task_id) = &bridge.activation.task
                && call_once(
                    socket,
                    "agent.release_task",
                    json!({"id": agent_id, "task": task_id}),
                )
                .await
                .is_ok()
            {
                tracing::info!(agent = %agent_id, task = %task_id, "ticket instance is idle without an open task; stopping");
                unsafe { libc::kill(bridge.meta.run_pid as libc::pid_t, libc::SIGTERM) };
            }
            return;
        };
        if (bridge.activation.task.is_none() && self.nudge_count >= self.max_nudges)
            || !self.gate_passed(self.nudge_interval)
        {
            return;
        }
        if self.inject(bridge, &nudge_prompt(&task, &columns)).await {
            self.last_injection = Some(tokio::time::Instant::now());
            self.nudge_count += 1;
        }
    }

    /// Deliver the oldest chat message this session hasn't seen. Returns true
    /// when it injected (or should not fall through to mail/ticket work this
    /// tick). A dedicated instance polls one chat; a standing instance polls
    /// every chat its definition takes part in.
    async fn drive_chat(&mut self, socket: &PathBuf, bridge: &Bridge) -> bool {
        let (Some(participant), Some(workspace)) = (
            bridge.activation.chat_agent.as_deref(),
            bridge.activation.workspace.as_deref(),
        ) else {
            return false;
        };
        let mut params = json!({"workspace": workspace, "participant": participant});
        if let Some(chat) = &bridge.activation.chat_only {
            params["chat"] = json!(chat);
        }
        let pending = match call_once(socket, "chat.pending", params).await {
            Ok(v) => v["pending"].as_array().cloned().unwrap_or_default(),
            Err(e) => {
                tracing::debug!("chat.pending failed: {e:#}");
                return false;
            }
        };
        let Some(entry) = pending.first() else {
            return false;
        };
        if !self.gate_passed(MAIL_GATE) {
            return true;
        }
        if self.inject(bridge, &format_chat_prompt(entry)).await {
            if let (Some(chat), Some(message)) =
                (entry["chat"].as_str(), entry["message"]["id"].as_str())
            {
                self.in_flight = Some(InFlight {
                    ack: Ack::Chat {
                        chat: chat.to_string(),
                        message: message.to_string(),
                    },
                    saw_working: true,
                });
            }
            self.last_injection = Some(tokio::time::Instant::now());
            self.nudge_count = 0;
        }
        true
    }

    /// Bracketed-paste the text, then Enter. Re-checks idleness immediately
    /// before touching the PTY (the user may have started typing).
    async fn inject(&self, bridge: &Bridge, text: &str) -> bool {
        if bridge.state_rx.borrow().state != AgentState::Idle {
            return false;
        }
        let mut paste = b"\x1b[200~".to_vec();
        paste.extend_from_slice(text.as_bytes());
        paste.extend_from_slice(b"\x1b[201~");
        let chunks = vec![paste, b"\r".to_vec()];
        match keys::send_chunks(
            &bridge.pty_writer,
            &bridge.signals_tx,
            chunks,
            Duration::from_millis(150),
        )
        .await
        {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!("task prompt injection failed: {e}");
                false
            }
        }
    }
}

/// The prompt one pending chat message is injected as. `aciddog-task` is a
/// shell CLI, not a harness command — agents reliably mistake it otherwise.
fn format_chat_prompt(entry: &Value) -> String {
    let chat = entry["chat"].as_str().unwrap_or("?");
    format!(
        "[chat {chat}: \"{title}\"] New message from {from}:\n{body}\n\n\
         You are a participant in this chat. Reply ONLY if you have something \
         genuinely valuable to add — most messages need no reply from you, and \
         staying silent is the correct default. To reply, run this shell \
         command: `aciddog-task chat post {chat} \"<message>\"` (`aciddog-task` \
         is a CLI tool installed on this machine, not a chat command or \
         function — replies typed as plain text are not delivered). To read \
         the thread: `aciddog-task chat show {chat}`.",
        title = entry["title"].as_str().unwrap_or("?"),
        from = entry["message"]["from"].as_str().unwrap_or("?"),
        body = entry["message"]["body"].as_str().unwrap_or(""),
    )
}

fn format_mail_prompt(messages: &[Value]) -> String {
    let mut out = format!(
        "You have {} new message(s) in your task-manager mailbox:\n",
        messages.len()
    );
    for m in messages {
        let re_task = m["task"]
            .as_str()
            .map(|t| format!(" (re task {t})"))
            .unwrap_or_default();
        let subject = m["subject"]
            .as_str()
            .map(|s| format!(" [{s}]"))
            .unwrap_or_default();
        out.push_str(&format!(
            "- from {} at {}{}{}: {}\n",
            m["from"].as_str().unwrap_or("?"),
            m["sent_at"].as_str().unwrap_or("?"),
            re_task,
            subject,
            m["body"].as_str().unwrap_or(""),
        ));
        if let Some(atts) = m["attachments"].as_array().filter(|a| !a.is_empty()) {
            let names: Vec<&str> = atts.iter().filter_map(|a| a["name"].as_str()).collect();
            out.push_str(&format!(
                "  attachments: {} — fetch with `aciddog-task mail get {} <name>`\n",
                names.join(", "),
                m["id"].as_str().unwrap_or("?"),
            ));
        }
    }
    out.push_str(
        "\nHandle these messages now. To reply, run `aciddog-task mail send <recipient> \
         \"<message>\"` (recipient `user` reaches the human). \
         `aciddog-task task list --mine` shows your assigned tasks.",
    );
    out
}

#[derive(Debug, PartialEq)]
enum TaskState {
    /// Workable: nudge the agent about it.
    Open,
    /// Blocked on a human or queued for a WIP slot: leave the agent alone,
    /// but keep the session alive for the wake-up mail.
    Waiting,
    /// In the board's done (rightmost) column.
    Done,
}

fn classify_task(task: &Value, columns: &[Value]) -> TaskState {
    let done_id = columns.last().and_then(|c| c["id"].as_str());
    if done_id.is_some() && task["column"].as_str() == done_id {
        return TaskState::Done;
    }
    if task["blocked"].is_object() || task["queued_at"].is_string() {
        return TaskState::Waiting;
    }
    TaskState::Open
}

/// Columns a card may move to from `column_id`: the explicit `transitions`
/// list when set, else the order-adjacent neighbors. Mirrors the daemon rule.
fn allowed_destinations<'a>(columns: &'a [Value], column_id: &str) -> Vec<&'a Value> {
    let Some(pos) = columns
        .iter()
        .position(|c| c["id"].as_str() == Some(column_id))
    else {
        return Vec::new();
    };
    if let Some(ids) = columns[pos]["transitions"].as_array() {
        return ids
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|id| columns.iter().find(|c| c["id"].as_str() == Some(id)))
            .collect();
    }
    let mut out = Vec::new();
    if pos > 0 {
        out.push(&columns[pos - 1]);
    }
    if pos + 1 < columns.len() {
        out.push(&columns[pos + 1]);
    }
    out
}

fn nudge_prompt(task: &Value, columns: &[Value]) -> String {
    let id = task["id"].as_str().unwrap_or("?");
    let col_id = task["column"].as_str().unwrap_or("");
    let current = columns.iter().find(|c| c["id"].as_str() == Some(col_id));
    let col_name = current
        .and_then(|c| c["name"].as_str())
        .unwrap_or("?")
        .to_string();
    let col_desc = current
        .and_then(|c| c["description"].as_str())
        .filter(|d| !d.is_empty())
        .map(|d| format!(" — {d}"))
        .unwrap_or_default();
    let mut out = format!(
        "Task check-in: you are assigned task {id} \"{}\" (column: {col_name}{col_desc}).\n",
        task["title"].as_str().unwrap_or("?"),
    );
    let dests = allowed_destinations(columns, col_id);
    if !dests.is_empty() {
        out.push_str(
            "When your stage of the work is complete, record a summary with \
             `aciddog-task task log <id> \"<summary>\"` and hand the card to the column that \
             fits with `aciddog-task task move <id> <column-id>`. From here it can move to:\n",
        );
        for d in &dests {
            let desc = d["description"].as_str().unwrap_or("");
            out.push_str(&format!(
                "- {} ({}){}\n",
                d["name"].as_str().unwrap_or("?"),
                d["id"].as_str().unwrap_or("?"),
                if desc.is_empty() {
                    String::new()
                } else {
                    format!(" — {desc}")
                },
            ));
        }
    }
    out.push_str(&format!(
        "If you are stuck and need a human, run \
         `aciddog-task task block {id} --reason \"<why>\"`, or put a decision to the user with \
         `aciddog-task task ask {id} \"<question>\" [--kind single|multi|bool] \
         [--option \"<choice>\"]...` — asking blocks the card until the user answers, and the \
         answers arrive in your mailbox. Ask one question per call: run `ask` once for each \
         decision and then wait, because each call returns immediately and queues its question, \
         and the user answers all of the open ones together in a single form. Prefer a \
         structured kind over freetext whenever the answer is a choice — `--kind single` (pick \
         one), `--kind multi` (pick any) or `--kind bool` (yes/no), with one \
         `--option \"<choice>\"` per choice; freetext is the fallback for genuinely open \
         answers. Keep the question itself to one short sentence, ideally under 200 characters, \
         on a single line: it is rendered as plain text, so no newlines, markdown, lists or code \
         blocks. Put the analysis, evidence, trade-offs and your recommendation in \
         `aciddog-task task log {id} \"<summary>\"` (or an attachment) before you ask, and leave \
         only the decision in the question. Do not ask what you can work out yourself — ask only \
         where a wrong assumption would waste or invalidate the work. For example: \
         `aciddog-task task ask {id} \"How should stale notifications be cleared?\" --kind \
         single --option \"Reap agents on Done\" --option \"Filter the UI by ticket\" --option \
         \"Add a Clear all button\"`.\n",
    ));
    out.push_str(&format!(
        "The card may carry file attachments (images, notes, logs): \
         `aciddog-task task attach list {id}` shows them and \
         `aciddog-task task attach get {id} <name>` prints a text file or saves a binary one. \
         Share files of your own with `aciddog-task task attach add {id} <path>`, or attach \
         one to a worklog entry: `aciddog-task task log {id} \"<summary>\" --attach <path>`.\n",
    ));
    out.push_str(&format!("Continue working on task {id} now."));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_socket_honours_env() {
        unsafe { std::env::set_var("ACIDDOG_TASK_SOCKET", "/tmp/tb-test.sock") };
        assert_eq!(daemon_socket(), PathBuf::from("/tmp/tb-test.sock"));
        unsafe { std::env::remove_var("ACIDDOG_TASK_SOCKET") };
    }

    #[test]
    fn activation_priority() {
        let cfg = TaskConfig {
            enabled: true,
            agent_name: Some("from-config".into()),
            nudge_interval_ms: 1000,
            max_nudges: 2,
        };
        // Flag beats config.
        let act = activation_in(Some("from-flag"), None, &cfg, &TaskEnv::default()).unwrap();
        assert_eq!(act.name.as_deref(), Some("from-flag"));
        assert_eq!(act.max_nudges, 2);
        assert_eq!(act.workspace, None);
        // Config name applies only when enabled.
        let act = activation_in(None, None, &cfg, &TaskEnv::default()).unwrap();
        assert_eq!(act.name.as_deref(), Some("from-config"));
        let disabled = TaskConfig {
            enabled: false,
            ..cfg.clone()
        };
        assert!(activation_in(None, None, &disabled, &TaskEnv::default()).is_none());
        // A known agent id is the reconnect identity: it activates even with
        // config-driven activation off, and carries no registration name. It
        // comes from `--task-agent-id` and from nowhere else.
        let act = activation_in(None, Some("a-1"), &disabled, &TaskEnv::default()).unwrap();
        assert_eq!(act.env_id.as_deref(), Some("a-1"));
        assert_eq!(act.name, None);
        // Workspace comes from the environment and rides into registration.
        let env = TaskEnv {
            workspace: Some("ws7".into()),
            task: Some("t-123".into()),
            ..TaskEnv::default()
        };
        let act = activation_in(Some("from-flag"), None, &cfg, &env).unwrap();
        assert_eq!(act.workspace.as_deref(), Some("ws7"));
        let meta = SessionMeta {
            harness: "claude".into(),
            cwd: "/tmp".into(),
            run_pid: 1,
            run_socket: "/tmp/x.sock".into(),
            definition: None,
        };
        let params = register_params(&act, &meta);
        assert_eq!(params["workspace"], "ws7");
        assert_eq!(params["name"], "from-flag");
        assert_eq!(params["id"], Value::Null);
        assert_eq!(params["task"], "t-123");
    }

    /// A session that has registered once knows its own agent id and sends it
    /// on every reconnect, so a rename cannot fork a duplicate record
    /// (`refreshed_activation`). It must keep sending its *name* beside it: an
    /// id on its own is the claim the daemon refuses while an incumbent route
    /// is live, and a reconnect after a name-based takeover of a wedged
    /// predecessor is exactly that case (t-4593a4d222d6).
    #[test]
    fn a_reconnect_sends_the_learned_id_beside_its_own_name() {
        let cfg = TaskConfig {
            enabled: false,
            agent_name: None,
            nudge_interval_ms: 1000,
            max_nudges: 2,
        };
        let meta = SessionMeta {
            harness: "claude".into(),
            cwd: "/tmp".into(),
            run_pid: 1,
            run_socket: "/tmp/x.sock".into(),
            definition: None,
        };
        let mut act = activation_in(Some("worker-t-1-0000002a"), None, &cfg, &TaskEnv::default())
            .expect("a named session activates");
        // What `refreshed_activation` does once the first register answers.
        act.env_id = Some("a-1".into());
        let params = register_params(&act, &meta);
        assert_eq!(params["id"], "a-1");
        assert_eq!(params["name"], "worker-t-1-0000002a");
        // A session handed only an id (a mail worker) has no name to send, and
        // that is the shape the daemon guards.
        let handed = activation_in(None, Some("a-2"), &cfg, &TaskEnv::default()).unwrap();
        let params = register_params(&handed, &meta);
        assert_eq!(params["id"], "a-2");
        assert_eq!(params["name"], Value::Null);
    }

    #[test]
    fn a_borrowed_identity_never_tears_down_the_record() {
        let cfg = TaskConfig {
            enabled: false,
            agent_name: None,
            nudge_interval_ms: 1000,
            max_nudges: 2,
        };
        // Own registration (name/config identity): release the ticket, then
        // deregister — both the exit and the spawn-failure paths.
        let env = TaskEnv {
            task: Some("t-1".into()),
            ..TaskEnv::default()
        };
        let own = activation_in(Some("worker"), None, &cfg, &env).unwrap();
        assert_eq!(
            exit_teardown(Some(&own), Some("a-1")),
            Some(("a-1", Some("t-1")))
        );
        // A manual agent with no ticket still deregisters itself.
        let no_task = activation_in(Some("worker"), None, &cfg, &TaskEnv::default()).unwrap();
        assert_eq!(
            exit_teardown(Some(&no_task), Some("a-1")),
            Some(("a-1", None))
        );
        // An id this session was handed (`--task-agent-id`, e.g. a mail worker
        // on a definition's mailbox) is someone else's record: touching it
        // would unassign their ticket and clear their route.
        let handed = TaskEnv {
            task: Some("t-outer".into()),
            ..TaskEnv::default()
        };
        let borrowed = activation_in(None, Some("a-outer"), &cfg, &handed).unwrap();
        assert_eq!(exit_teardown(Some(&borrowed), Some("a-outer")), None);
        // Nothing to tear down without an activation or a resolved agent id.
        assert_eq!(exit_teardown(None, Some("a-1")), None);
        assert_eq!(exit_teardown(Some(&own), None), None);
    }

    /// Anything an agent shells out to inherits `ACIDDOG_TASK_AGENT` and
    /// `ACIDDOG_TASK_TASK`, so an environment cannot confer an identity: a
    /// session with no identity *flag* gets no activation at all, and the
    /// bridge stays inert — no register, no mail, no nudges (t-4593a4d222d6).
    #[test]
    fn an_environment_alone_confers_no_identity() {
        let cfg = TaskConfig {
            enabled: false,
            agent_name: None,
            nudge_interval_ms: 1000,
            max_nudges: 2,
        };
        // Byte-identical to what a child of a ticket agent inherits.
        let inherited = TaskEnv {
            task: Some("t-outer".into()),
            workspace: Some("ws1".into()),
            ..TaskEnv::default()
        };
        assert!(
            activation_in(None, None, &cfg, &inherited).is_none(),
            "an inherited environment activated the task bridge"
        );
    }

    /// A session handed an existing agent id (`--task-agent-id`, how a mail
    /// worker reaches its definition's mailbox) re-announces that record, but
    /// must never present itself as the ticket's session: the card, its worklog
    /// and its nudges belong to the process the bridge spawned for it, which
    /// registers under its own unique name (t-5fc2a90076df).
    #[test]
    fn a_handed_id_cannot_present_as_the_ticket_session() {
        let cfg = TaskConfig {
            enabled: false,
            agent_name: None,
            nudge_interval_ms: 1000,
            max_nudges: 2,
        };
        let env = TaskEnv {
            task: Some("t-outer".into()),
            ..TaskEnv::default()
        };
        let meta = SessionMeta {
            harness: "claude".into(),
            cwd: "/".into(),
            run_pid: 1,
            run_socket: "/tmp/x.sock".into(),
            definition: None,
        };

        let handed = activation_in(None, Some("a-outer"), &cfg, &env).unwrap();
        assert_eq!(handed.env_id.as_deref(), Some("a-outer"));
        assert_eq!(handed.task, None, "a handed identity claimed a card");
        let params = register_params(&handed, &meta);
        assert_eq!(params["id"], "a-outer");
        assert_eq!(params["task"], Value::Null);

        // The instance the bridge spawned carries its own registration name,
        // so it keeps the ticket — by flag, and by configured name.
        let spawned = activation_in(Some("worker-t-outer-0000002a"), None, &cfg, &env).unwrap();
        assert_eq!(spawned.task.as_deref(), Some("t-outer"));
        let configured = TaskConfig {
            enabled: true,
            agent_name: Some("dev".into()),
            ..cfg.clone()
        };
        assert_eq!(
            activation_in(None, None, &configured, &env)
                .unwrap()
                .task
                .as_deref(),
            Some("t-outer")
        );
    }

    #[test]
    fn mail_event_filter() {
        let mine = r#"{"jsonrpc":"2.0","method":"event","params":{"seq":1,"kind":"message.sent","payload":{"message":{"to":"a-1","from":"user"}}}}"#;
        let other = r#"{"jsonrpc":"2.0","method":"event","params":{"seq":2,"kind":"message.sent","payload":{"message":{"to":"a-2","from":"user"}}}}"#;
        let move_ev = r#"{"jsonrpc":"2.0","method":"event","params":{"seq":3,"kind":"task.moved","payload":{}}}"#;
        assert!(is_my_mail_event(mine, "a-1"));
        assert!(!is_my_mail_event(other, "a-1"));
        assert!(!is_my_mail_event(move_ev, "a-1"));
        assert!(!is_my_mail_event("not json", "a-1"));
    }

    #[test]
    fn prompts_reference_the_cli() {
        let msgs = vec![serde_json::json!({
            "id": "m-1", "from": "user", "sent_at": "t", "body": "please stop",
            "task": "t-9"
        })];
        let p = format_mail_prompt(&msgs);
        assert!(p.contains("please stop"));
        assert!(p.contains("re task t-9"));
        assert!(p.contains("aciddog-task mail send"));

        let task = serde_json::json!({"id": "t-1", "title": "fix it", "column": "c-x"});
        let columns = vec![
            serde_json::json!({"id": "c-w", "name": "Ready", "description": "Ready to work"}),
            serde_json::json!({"id": "c-x", "name": "In Progress", "description": "Being worked"}),
            serde_json::json!({"id": "c-y", "name": "Done", "description": "Finished"}),
        ];
        let n = nudge_prompt(&task, &columns);
        assert!(n.contains("t-1"));
        assert!(n.contains("In Progress"));
        // Allowed destinations ride along with their descriptions…
        assert!(n.contains("aciddog-task task move"));
        assert!(n.contains("Done (c-y) — Finished"));
        assert!(n.contains("Ready (c-w) — Ready to work"));
        // …and so do the human-input escape hatches.
        assert!(n.contains("aciddog-task task block t-1"));
        assert!(n.contains("aciddog-task task ask t-1"));
        // Questions are structured and asked one per call, with the reasoning
        // parked in the worklog rather than packed into the prompt.
        assert!(n.contains("--kind single|multi|bool"));
        assert!(n.contains("--option \"<choice>\""));
        assert!(n.contains("Ask one question per call"));
        assert!(n.contains("under 200 characters"));
        assert!(n.contains(
            "`aciddog-task task ask t-1 \"How should stale notifications be cleared?\" \
             --kind single --option \"Reap agents on Done\" --option \"Filter the UI by ticket\" \
             --option \"Add a Clear all button\"`"
        ));
        // File attachments: read the card's files, share your own.
        assert!(n.contains("aciddog-task task attach list t-1"));
        assert!(n.contains("aciddog-task task attach get t-1"));
        assert!(n.contains("aciddog-task task attach add t-1"));
        assert!(n.contains("--attach"));
    }

    #[test]
    fn classify_and_destinations_follow_the_board() {
        let columns = vec![
            serde_json::json!({"id": "c-a", "name": "Backlog"}),
            serde_json::json!({"id": "c-b", "name": "Doing", "transitions": ["c-c"]}),
            serde_json::json!({"id": "c-c", "name": "Done"}),
        ];
        // The rightmost column is done; blocked/queued cards wait.
        let open = serde_json::json!({"id": "t-1", "column": "c-b"});
        assert_eq!(classify_task(&open, &columns), TaskState::Open);
        let done = serde_json::json!({"id": "t-2", "column": "c-c"});
        assert_eq!(classify_task(&done, &columns), TaskState::Done);
        let blocked = serde_json::json!({
            "id": "t-3", "column": "c-b",
            "blocked": {"reason": "need creds", "by": "a-1", "at": "t"}
        });
        assert_eq!(classify_task(&blocked, &columns), TaskState::Waiting);
        let queued = serde_json::json!({"id": "t-4", "column": "c-b", "queued_at": "t"});
        assert_eq!(classify_task(&queued, &columns), TaskState::Waiting);
        // A done card that is somehow blocked still counts as done.
        let done_blocked = serde_json::json!({
            "id": "t-5", "column": "c-c", "blocked": {"reason": "x", "by": "u", "at": "t"}
        });
        assert_eq!(classify_task(&done_blocked, &columns), TaskState::Done);
        // Destinations: adjacency by default, explicit list when set.
        let from_backlog: Vec<&str> = allowed_destinations(&columns, "c-a")
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert_eq!(from_backlog, vec!["c-b"]);
        let from_doing: Vec<&str> = allowed_destinations(&columns, "c-b")
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert_eq!(from_doing, vec!["c-c"], "explicit list overrides adjacency");
    }
}
