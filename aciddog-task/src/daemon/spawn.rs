//! Ephemeral agent lifecycle: spawn detached `aciddog-run` sessions for
//! template assignments, mirror their live state, and destroy them when the
//! task is unassigned/completed. Also watches persistent agents' run sockets
//! so the board shows live state badges.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::Shared;
use super::store::Teardown;
use crate::model::{ACTOR_SYSTEM, ACTOR_USER, AgentKind, AgentTemplate};

pub fn pid_alive(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// SIGTERM, up to 5s grace, then SIGKILL the process group. aciddog-run
/// forwards SIGTERM to the harness child, so graceful shutdown usually wins.
async fn kill_gracefully(pid: u32) {
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    for _ in 0..50 {
        if !pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The spawn used process_group(0), so -pid nukes stragglers too.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}

/// Destroy an ephemeral agent. The record is removed *first*: the child
/// watcher treats "record gone" as an intentional teardown, not a crash.
pub async fn teardown(shared: Shared, td: Teardown) {
    let Ok(agent) = shared.mutate(|s| s.remove_agent(&td.agent_id)) else {
        return; // already gone (double teardown is harmless)
    };
    tracing::info!(agent = %agent.name, reason = %td.reason, "tearing down ephemeral agent");
    if let Some(pid) = agent.spawned_pid {
        kill_gracefully(pid).await;
    }
    if let Some(task_id) = &td.task_id {
        let _ = shared.mutate(|s| {
            if s.task(task_id).is_none() {
                return Ok(()); // task deleted; nothing to log against
            }
            s.worklog_append(
                task_id,
                ACTOR_SYSTEM,
                &format!("ephemeral agent {} destroyed ({})", agent.name, td.reason),
            )?;
            Ok(())
        });
    }
}

fn spawn_process(
    shared: &Shared,
    agent_id: &str,
    template: &AgentTemplate,
    task_id: &str,
) -> anyhow::Result<tokio::process::Child> {
    let log_path = shared.dirs.agent_log_file(agent_id);
    if let Some(parent) = log_path.parent() {
        crate::dirs::ensure_private_dir(parent)?;
    }
    let out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let err = out.try_clone()?;

    let mut cmd = std::process::Command::new(&shared.config.run_bin);
    cmd.arg("run")
        .arg(&template.harness)
        .args(&template.args)
        .current_dir(&template.cwd)
        .envs(&template.env)
        .env("ACIDDOG_TASK_AGENT", agent_id)
        .env("ACIDDOG_TASK_SOCKET", shared.dirs.socket_path())
        .env("ACIDDOG_TASK_TASK", task_id)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    // Own process group: survives daemon restarts, and teardown can
    // group-kill stragglers.
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);

    let mut cmd = tokio::process::Command::from(cmd);
    cmd.kill_on_drop(false);
    Ok(cmd.spawn()?)
}

/// Spawn the agent process for a template assignment and babysit it until it
/// exits. Owns the crash path: worklog + (optional single respawn) or
/// unassign + mail the user.
pub async fn run_ephemeral(
    shared: Shared,
    agent_id: String,
    template: AgentTemplate,
    task_id: String,
) {
    loop {
        let child = match spawn_process(&shared, &agent_id, &template, &task_id) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(template = %template.name, error = %e, "ephemeral spawn failed");
                let _ = shared.mutate(|s| {
                    s.remove_agent(&agent_id)?; // also unassigns the task
                    if s.task(&task_id).is_some() {
                        s.worklog_append(
                            &task_id,
                            ACTOR_SYSTEM,
                            &format!("failed to spawn ephemeral agent: {e}"),
                        )?;
                    }
                    s.send_mail(
                        ACTOR_SYSTEM,
                        ACTOR_USER,
                        Some(task_id.clone()),
                        &format!(
                            "Failed to spawn an agent from template '{}': {e}",
                            template.name
                        ),
                    )?;
                    Ok(())
                });
                return;
            }
        };
        let pid = child.id().unwrap_or(0);
        tracing::info!(agent = %agent_id, pid, template = %template.name, "spawned ephemeral agent");
        if shared
            .mutate(|s| s.set_spawned_pid(&agent_id, pid))
            .is_err()
        {
            // Torn down between spawn and bookkeeping — kill and stop.
            kill_gracefully(pid).await;
            reap(child).await;
            return;
        }

        let status = reap(child).await;

        // Record gone => teardown killed it on purpose.
        if shared.read(|s| s.agent(&agent_id).is_none()) {
            return;
        }
        let respawned = shared
            .read(|s| s.agent(&agent_id).map(|a| a.respawned))
            .unwrap_or(true);
        tracing::warn!(agent = %agent_id, ?status, "ephemeral agent exited unexpectedly");
        let will_respawn = template.restart_on_crash && !respawned;
        let _ = shared.mutate(|s| {
            if s.task(&task_id).is_some() {
                let detail = match status {
                    Some(code) => format!("exit code {code}"),
                    None => "killed by signal".into(),
                };
                let action = if will_respawn {
                    "respawning once"
                } else {
                    "unassigning"
                };
                s.worklog_append(
                    &task_id,
                    ACTOR_SYSTEM,
                    &format!("agent exited unexpectedly ({detail}); {action}"),
                )?;
            }
            if will_respawn {
                s.mark_respawned(&agent_id);
            } else {
                s.remove_agent(&agent_id)?; // unassigns the task
                s.send_mail(
                    ACTOR_SYSTEM,
                    ACTOR_USER,
                    Some(task_id.clone()),
                    &format!(
                        "Ephemeral agent from template '{}' died while working on task {task_id}; the task is unassigned.",
                        template.name
                    ),
                )?;
            }
            Ok(())
        });
        if !will_respawn {
            return;
        }
    }
}

async fn reap(mut child: tokio::process::Child) -> Option<i32> {
    match child.wait().await {
        Ok(status) => status.code(),
        Err(_) => None,
    }
}

/// After a daemon restart we are no longer the parent of a live ephemeral's
/// process; poll its pid instead of waiting on a Child.
pub async fn watch_readopted(shared: Shared, agent_id: String) {
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let Some(agent) = shared.read(|s| s.agent(&agent_id).cloned()) else {
            return; // torn down
        };
        let Some(pid) = agent.spawned_pid else { return };
        if !pid_alive(pid) {
            dead_agent_cleanup(&shared, &agent_id).await;
            return;
        }
    }
}

/// Shared "the process is gone" cleanup used by re-adopted watchers and the
/// startup recovery sweep. No respawn (we lost the template context's child
/// handle across the restart; keep it predictable).
pub async fn dead_agent_cleanup(shared: &Shared, agent_id: &str) {
    let Some(agent) = shared.read(|s| s.agent(agent_id).cloned()) else {
        return;
    };
    let task = shared.read(|s| {
        s.tasks()
            .iter()
            .find(|t| t.assignee.as_deref() == Some(agent_id))
            .map(|t| t.id.clone())
    });
    tracing::warn!(agent = %agent.name, "ephemeral agent process is dead; cleaning up");
    let _ = shared.mutate(|s| {
        s.remove_agent(agent_id)?;
        if let Some(task_id) = &task {
            if s.task(task_id).is_some() {
                s.worklog_append(
                    task_id,
                    ACTOR_SYSTEM,
                    &format!("ephemeral agent {} found dead; unassigned", agent.name),
                )?;
            }
            s.send_mail(
                ACTOR_SYSTEM,
                ACTOR_USER,
                Some(task_id.clone()),
                &format!(
                    "Ephemeral agent '{}' was found dead; task {task_id} is unassigned.",
                    agent.name
                ),
            )?;
        }
        Ok(())
    });
}

/// Follow an agent's aciddog-run socket and mirror its live state onto the
/// agent record (`agent.changed` events → web badges). Works for persistent
/// and ephemeral agents alike; lifecycle decisions stay with the child
/// watcher / taskbridge — this is telemetry only.
pub async fn monitor_state(shared: Shared, agent_id: String, socket: String) {
    // One monitor per agent; re-registration reuses the running one.
    {
        let mut monitors = shared.monitors.lock().unwrap();
        if !monitors.insert(agent_id.clone()) {
            return;
        }
    }
    let result = monitor_state_inner(&shared, &agent_id, &socket).await;
    shared.monitors.lock().unwrap().remove(&agent_id);
    // The socket is gone: persistent agents go offline; ephemeral lifecycle
    // is owned elsewhere, just stop claiming a live state.
    let kind = shared.read(|s| s.agent(&agent_id).map(|a| a.kind));
    match kind {
        Some(AgentKind::Persistent) => {
            let _ = shared.mutate(|s| s.set_agent_offline(&agent_id));
        }
        Some(AgentKind::Ephemeral) => {
            let _ = shared.mutate(|s| s.set_agent_run_state(&agent_id, None));
        }
        None => {}
    }
    if let Err(e) = result {
        tracing::debug!(agent = %agent_id, error = %e, "state monitor ended");
    }
}

async fn monitor_state_inner(shared: &Shared, agent_id: &str, socket: &str) -> anyhow::Result<()> {
    let mut budget = Duration::from_secs(20);
    loop {
        let Some(stream) = connect_with_backoff(socket, budget).await else {
            anyhow::bail!("socket never became connectable");
        };
        match follow(shared, agent_id, stream).await {
            FollowEnd::SessionExited => return Ok(()),
            FollowEnd::AgentGone => return Ok(()),
            FollowEnd::Disconnected => {
                // Transient error while the runner may still be alive.
                if shared.read(|s| s.agent(agent_id).is_none()) {
                    return Ok(());
                }
                budget = Duration::from_secs(5);
            }
        }
    }
}

async fn connect_with_backoff(path: &str, budget: Duration) -> Option<UnixStream> {
    let deadline = tokio::time::Instant::now() + budget;
    let mut delay = Duration::from_millis(100);
    loop {
        match UnixStream::connect(path).await {
            Ok(s) => return Some(s),
            Err(_) => {
                if tokio::time::Instant::now() + delay > deadline {
                    return None;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        }
    }
}

enum FollowEnd {
    SessionExited,
    AgentGone,
    Disconnected,
}

/// Handshake (`state.get` for the current value + `state.subscribe` for the
/// stream) and mirror updates until the runner exits or the socket drops.
async fn follow(shared: &Shared, agent_id: &str, mut stream: UnixStream) -> FollowEnd {
    let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"state.get\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"state.subscribe\"}\n";
    if stream.write_all(handshake.as_bytes()).await.is_err() {
        return FollowEnd::Disconnected;
    }
    let mut lines = BufReader::new(stream).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                match message_state(&msg) {
                    Msg::State(state) => {
                        if shared
                            .mutate(|s| s.set_agent_run_state(agent_id, Some(state.clone())))
                            .is_err()
                        {
                            return FollowEnd::AgentGone;
                        }
                    }
                    Msg::Exited => return FollowEnd::SessionExited,
                    Msg::Other => {}
                }
            }
            Ok(None) | Err(_) => return FollowEnd::Disconnected,
        }
    }
}

enum Msg {
    State(String),
    Exited,
    Other,
}

/// Extract the agent state from either the `state.get` response
/// (`{"id":1,"result":{"state":…}}`) or a `state.changed` notification
/// (`{"method":"state.changed","params":{"state":…}}`). Mirrors
/// `bridge/src/agentmon.rs`.
fn message_state(msg: &serde_json::Value) -> Msg {
    match msg.get("method").and_then(|m| m.as_str()) {
        Some("state.changed") => msg
            .pointer("/params/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
        Some("session.exited") => Msg::Exited,
        Some(_) => Msg::Other,
        None => msg
            .pointer("/result/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
    }
}

/// Startup sweep after a daemon restart: re-adopt live ephemerals, clean up
/// dead ones, and flip persistent agents whose runner died to Offline.
pub async fn recover(shared: &Shared) {
    let agents = shared.read(|s| s.agents().to_vec());
    for agent in agents {
        match agent.kind {
            AgentKind::Ephemeral => match agent.spawned_pid {
                Some(pid) if pid_alive(pid) => {
                    tracing::info!(agent = %agent.name, pid, "re-adopting live ephemeral agent");
                    tokio::spawn(watch_readopted(shared.clone(), agent.id.clone()));
                    if let Some(socket) = agent.run_socket.clone() {
                        tokio::spawn(monitor_state(shared.clone(), agent.id.clone(), socket));
                    }
                }
                _ => dead_agent_cleanup(shared, &agent.id).await,
            },
            AgentKind::Persistent => {
                let alive = agent.run_pid.is_some_and(pid_alive);
                if alive {
                    if let Some(socket) = agent.run_socket.clone() {
                        tokio::spawn(monitor_state(shared.clone(), agent.id.clone(), socket));
                    }
                } else if agent.status == crate::model::AgentStatus::Online {
                    let _ = shared.mutate(|s| s.set_agent_offline(&agent.id));
                }
            }
        }
    }
}
