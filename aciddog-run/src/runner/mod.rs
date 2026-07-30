pub mod chatlog;
pub mod client;
pub mod creds;
pub mod discover;
pub mod emu;
pub mod env_keys;
pub mod integrate;
pub mod keys;
pub mod pty;
pub mod registry;
pub mod rpc;
pub mod script;
pub mod session;
pub mod socket;
pub mod state;
pub mod taskbridge;
pub mod term;
pub mod terminal;
pub mod trust;

use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::signal::unix::{SignalKind, signal};

use crate::config::Config;
use crate::dirs::Dirs;

pub const HARNESSES: &[&str] = &["claude", "codex", "copilot", "pi", "omp"];

struct RegistryGuard {
    dirs: Dirs,
    pid: u32,
}

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        registry::cleanup(&self.dirs, self.pid);
    }
}

/// Everything `run` was invoked with. Flags must precede the harness
/// positional on the CLI (trailing_var_arg swallows them otherwise).
pub struct RunParams<'a> {
    pub harness: &'a str,
    pub args: &'a [String],
    pub task_agent: Option<&'a str>,
    /// An *existing* aciddog-task agent id to register as (reconnect
    /// identity). The only source of one: `ACIDDOG_TASK_AGENT` in the
    /// environment is a session's output, never its input (t-4593a4d222d6).
    pub task_agent_id: Option<&'a str>,
    /// Workspace agent-definition tag (registry + session.info). Distinct
    /// from the aciddog-task agent identity in `task_agent`.
    pub agent_name: Option<&'a str>,
    /// Model for the harness handler to map; empty = unset.
    pub model: &'a str,
    /// Initial interactive prompt for the handler to map; empty = unset.
    pub prompt: &'a str,
    /// Per-session system instructions, composed with the harness default.
    pub system_prompt: &'a str,
    pub system_prompt_mode: crate::system_prompt::SystemPromptMode,
    /// Tool ids to disable; the harness handler maps each to its own
    /// disable mechanism (unknown ids are harmless).
    pub disabled_tools: &'a [String],
    /// Subman account for a shared per-account credential workspace
    /// (claude/codex; main.rs handles Copilot's global switch).
    pub subscription: Option<&'a str>,
    /// Harness-native session id to resume (task hand-backs).
    pub resume_session: Option<&'a str>,
    /// Print ready JSON on stdout and exit instead of attaching.
    pub detach: bool,
}

pub fn run_session(params: &RunParams, config: &Config, dirs: &Dirs) -> Result<i32> {
    dirs.ensure_runtime()
        .context("failed to create runtime dir")?;
    let initial_size = term::size();
    // The child's stderr lands in the shared log after daemonize; remember
    // where the log ends now so a startup failure can quote the child's own
    // error instead of pointing at the file.
    let log_offset = std::fs::metadata(dirs.log_file())
        .map(|m| m.len())
        .unwrap_or(0);
    let mut ready_pipe = [0; 2];
    if unsafe { libc::pipe(ready_pipe.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error()).context("failed to create readiness pipe");
    }
    // Fork before creating threads or a runtime. The child becomes a session
    // leader with no controlling terminal and owns the harness for its entire
    // lifetime; the parent is only the first attach client.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        unsafe {
            libc::close(ready_pipe[0]);
            libc::close(ready_pipe[1]);
        }
        return Err(std::io::Error::last_os_error()).context("failed to fork session host");
    }
    if pid > 0 {
        unsafe { libc::close(ready_pipe[1]) };
        let mut status = 0u8;
        let read = unsafe {
            libc::read(
                ready_pipe[0],
                (&mut status as *mut u8).cast(),
                std::mem::size_of::<u8>(),
            )
        };
        unsafe { libc::close(ready_pipe[0]) };
        if read != 1 || status != b'R' {
            let mut child_status = 0;
            // waitpid first: the child prints its error on the way out, so
            // after it is reaped the log tail is complete.
            unsafe { libc::waitpid(pid, &mut child_status, 0) };
            match child_error(&dirs.log_file(), log_offset) {
                Some(reason) => anyhow::bail!("{reason}"),
                None => anyhow::bail!(
                    "session host {pid} failed during startup (see {})",
                    dirs.log_file().display()
                ),
            }
        }
        if params.detach {
            // The readiness byte arrives after the socket binds, so the
            // session is connectable the moment this prints.
            println!(
                "{}",
                serde_json::json!({
                    "pid": pid as u32,
                    "socket": registry::socket_path(dirs, pid as u32),
                    "harness": params.harness,
                })
            );
            return Ok(0);
        }
        return terminal::attach(dirs, Some(pid as u32));
    }
    unsafe { libc::close(ready_pipe[0]) };
    let result = daemonize_stdio(dirs)
        .and_then(|()| run_host(params, config, dirs, initial_size, ready_pipe[1]));
    if result.is_err() {
        unsafe {
            libc::write(ready_pipe[1], (b"E" as *const [u8; 1]).cast(), 1);
            libc::close(ready_pipe[1]);
        }
    }
    result
}

fn run_host(
    params: &RunParams,
    config: &Config,
    dirs: &Dirs,
    initial_size: (u16, u16),
    ready_fd: libc::c_int,
) -> Result<i32> {
    let RunParams {
        harness,
        args,
        task_agent,
        task_agent_id,
        agent_name,
        model,
        prompt,
        system_prompt,
        system_prompt_mode,
        disabled_tools,
        subscription,
        resume_session,
        ..
    } = *params;
    let overrides = config.runner.harness.get(harness);
    let bin = match overrides.and_then(|h| h.bin.clone()) {
        Some(bin) => bin,
        None if HARNESSES.contains(&harness) => harness.to_string(),
        None => anyhow::bail!(
            "unknown harness '{harness}' (expected one of {}, or a `harness \"{harness}\"` \
             config block with a `bin` override)",
            HARNESSES.join(", ")
        ),
    };

    init_logging(dirs);
    let pid = std::process::id();
    let socket_path = registry::socket_path(dirs, pid);
    let _ = std::fs::remove_file(&socket_path);

    // Resolved early so launch handlers know this session is task-driven
    // (they strip interactive-only tools like claude's AskUserQuestion).
    let task_activation = taskbridge::activation(task_agent, task_agent_id, &config.runner.task);

    // Per-harness handler script (launch injection, hook mapping, rules,
    // optional automation).
    let adapter: Arc<dyn state::adapter::HarnessAdapter> =
        Arc::from(script::loader::adapter_for(harness, dirs)?);
    let effective_system_prompt = crate::system_prompt::resolve(
        config.runner.system_prompts.get(harness),
        (!system_prompt.is_empty()).then_some(system_prompt),
        system_prompt_mode,
    );
    if let Some(prompt) = &effective_system_prompt {
        crate::system_prompt::validate_supported(harness, prompt.mode)?;
    }
    let hooks_wanted = overrides.and_then(|h| h.hooks).unwrap_or(true);

    let mut envs = vec![
        ("ACIDDOG_RUN".to_string(), "1".to_string()),
        (
            "ACIDDOG_RUN_SOCKET".to_string(),
            socket_path.display().to_string(),
        ),
        ("ACIDDOG_RUN_SESSION".to_string(), pid.to_string()),
    ];
    // Headless spawns (bridge/task daemon) have no TERM, and harnesses read
    // it once at startup to decide on color — the emulator and every attach
    // client speak 256color, so guarantee it.
    if std::env::var("TERM").map_or(true, |t| t.is_empty() || t == "dumb") {
        envs.push(("TERM".to_string(), "xterm-256color".to_string()));
    }
    // Per-session credential isolation, resolved BEFORE the launch plan:
    // pi/omp handlers scope model resolution to the subscription's provider.
    // The sweep first reclaims dirs left behind by killed hosts.
    creds::sweep(dirs);
    let mut cred_session = None;
    let mut subscription_ref = None;
    let mut subscription_provider = String::new();
    if let Some(spec) = subscription {
        // Session metadata carries the resolved qualified form on BOTH paths,
        // so badges, `sessions --json` and the web UI's per-account agent
        // counts (which key on `provider/name`) stay unambiguous.
        let (provider, name) = if creds::isolated_providers(harness).is_empty() {
            // Global-switch harnesses (copilot): main.rs already flipped the
            // active account before the spawn, so there is nothing to
            // materialize here — only the ref to qualify.
            creds::resolve_global_switch(harness, spec)?
        } else {
            let (provider, name) = creds::resolve_subscription(harness, spec)?;
            // Multi-provider harnesses need model refs scoped to the provider.
            if matches!(harness, "pi" | "omp") {
                subscription_provider = creds::pi_provider_key(&provider).to_string();
            }
            let (session, cred_env) = creds::materialize(dirs, harness, &provider, &name, pid)?;
            envs.extend(cred_env);
            cred_session = Some(session);
            (provider, name)
        };
        subscription_ref = Some(format!("{provider}/{name}"));
    }
    // Live cross-harness token propagation for the session's workspace.
    let sync_watcher = cred_session.as_ref().and_then(creds::spawn_watcher);

    let launch_ctx = state::adapter::LaunchCtx {
        socket_path: &socket_path,
        cache_dir: &dirs.ext_cache(),
        home: &dirs.home,
        user_args: args,
        model,
        prompt,
        system_prompt: effective_system_prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str())
            .unwrap_or(""),
        system_prompt_mode: effective_system_prompt
            .as_ref()
            .map(|prompt| prompt.mode)
            .unwrap_or(crate::system_prompt::SystemPromptMode::Append),
        task_session: task_activation.is_some(),
        disabled_tools,
        subscription_provider: &subscription_provider,
        resume_session: resume_session.unwrap_or(""),
    };
    let plan = if hooks_wanted {
        adapter.prepare_launch(&launch_ctx)?
    } else {
        use state::adapter::HarnessAdapter as _;
        state::adapter::HeuristicsOnly.prepare_launch(&launch_ctx)?
    };

    let (rows, cols) = initial_size;
    envs.extend(plan.extra_env.iter().cloned());

    // aciddog-task integration: resolve the agent identity and register
    // before spawn so the harness env carries the real agent id (the
    // `aciddog-task` CLI's identity). Daemon absent = identity best-effort;
    // the bridge task keeps retrying in the background.
    let session_cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Pre-answer the harness's first-run folder-trust gate for this cwd.
    // Every ticket worktree is a path claude has never seen, and nobody is
    // there to answer the selector — a session that hits it registers as a
    // working agent and then does nothing at all. Must happen before spawn,
    // and after the credential env is known: an isolated session reads its
    // own copy of the state file, not the human's.
    trust::seed(harness, Path::new(&session_cwd), dirs, &envs);

    let pinned = std::env::var("ACIDDOG_PINNED_AGENT").is_ok_and(|value| value == "1");
    let mail_worker = std::env::var("ACIDDOG_MAIL_WORKER").is_ok_and(|value| value == "1");
    let chat_id = task_activation
        .as_ref()
        .and_then(|act| act.chat_only.clone());
    let chat = chat_id.is_some();
    let task_meta = taskbridge::SessionMeta {
        harness: harness.to_string(),
        cwd: session_cwd.clone(),
        run_pid: pid,
        run_socket: socket_path.display().to_string(),
        definition: params.agent_name.map(str::to_owned),
    };
    // A session started in `/` is a session nobody meant to start there: the
    // bridge spawns into a workspace directory, and a harness in `/` stops on
    // its first-run folder-trust gate and never does any work (t-5fc2a90076df).
    // Say so once, with the identity, so the next one is attributable.
    if session_cwd == "/" {
        tracing::warn!(
            agent = ?params.agent_name,
            task = ?task_activation.as_ref().and_then(|act| act.task.as_deref()),
            "session starting in '/' — no spawner sets that cwd, and the harness \
             will stop on its folder-trust prompt"
        );
    }
    // A dedicated chat instance deliberately has no daemon identity: nothing
    // can address it a ticket or mail, so chat never competes with them.
    let task_agent_id = task_activation
        .as_ref()
        .filter(|act| act.chat_only.is_none())
        .and_then(|act| taskbridge::register_blocking(act, &task_meta));
    if task_activation
        .as_ref()
        .is_some_and(|act| act.task.is_some())
        && task_agent_id.is_none()
    {
        anyhow::bail!("task-owned agent could not register and claim its ticket");
    }

    // The harness's own session id, filled by whichever channel reveals it
    // first: hook payloads (claude/codex), the pi/omp extension, or the
    // chatlog capture matching copilot's transcript file.
    let native_session = Arc::new(std::sync::Mutex::new(None));
    let chat_log = chatlog::Capture::start(chatlog::Start {
        harness,
        cwd: &session_cwd,
        agent: agent_name,
        task: task_activation.as_ref().and_then(|a| a.task.as_deref()),
        pid,
        native_session: Arc::clone(&native_session),
    });
    if let (Some(capture), Some(task)) = (
        chat_log.as_ref(),
        task_activation.as_ref().and_then(|a| a.task.as_deref()),
    ) {
        taskbridge::attach_chat_log_blocking(
            task,
            capture.id(),
            task_agent_id.as_deref(),
            task_meta.run_pid,
        );
    }
    // The harness's CLI identity. `pty::spawn` scrubs every one of these keys
    // off the inherited environment first (`env_keys`), so what a harness gets
    // is exactly what this session owns: a stray session pushes nothing back
    // and its `aciddog-task` reports no identity at all.
    //
    // A chat instance gets no ACIDDOG_TASK_AGENT — it has no mailbox identity
    // — but still needs the socket and workspace so `aciddog-task chat post`
    // works from inside the harness (it posts as ACIDDOG_CHAT_AGENT).
    if task_agent_id.is_some() || chat {
        envs.push((
            "ACIDDOG_TASK_SOCKET".to_string(),
            taskbridge::daemon_socket().display().to_string(),
        ));
        // The workspace scopes the CLI's default board inside the harness.
        if let Some(ws) = task_activation.as_ref().and_then(|a| a.workspace.clone()) {
            envs.push(("ACIDDOG_TASK_WORKSPACE".to_string(), ws));
        }
    }
    // Chat participants — a dedicated instance and a standing (pinned) one
    // alike — post as their definition name, which is what the CLI reads out
    // of ACIDDOG_CHAT_AGENT. Gated on *being* one of those two, because the
    // name itself can only have arrived by inheritance: pushing it back for a
    // ticket session started inside a chat agent's harness would let its
    // `aciddog-task chat post` speak as that agent — the same badge-borrowing,
    // one identity over.
    if (chat || pinned)
        && let Some(chat_agent) = task_activation.as_ref().and_then(|a| a.chat_agent.clone())
    {
        envs.push(("ACIDDOG_CHAT_AGENT".to_string(), chat_agent));
    }
    if let Some(id) = &task_agent_id {
        envs.push(("ACIDDOG_TASK_AGENT".to_string(), id.clone()));
        if let Some(task) = task_activation.as_ref().and_then(|a| a.task.clone()) {
            envs.push(("ACIDDOG_TASK_TASK".to_string(), task));
        }
    }

    let harness_started = std::time::Instant::now();
    let pty_session = match pty::spawn(&bin, &plan.args, pty::size(rows, cols), &envs) {
        Ok(session) => session,
        Err(error) => {
            // Same ownership rule as the exit path: a session running under an
            // inherited agent id never tears down the record it borrowed.
            if let Some((id, task)) =
                taskbridge::exit_teardown(task_activation.as_ref(), task_agent_id.as_deref())
            {
                if let Some(task) = task {
                    taskbridge::release_task_blocking(id, task);
                }
                taskbridge::deregister_blocking(id);
            }
            return Err(error);
        }
    };

    let master = Arc::new(Mutex::new(pty_session.master));
    let pty_writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(pty_session.writer));
    let emu = Arc::new(Mutex::new(emu::Emulator::new(
        rows,
        cols,
        config.runner.scrollback,
    )));
    let mut child = pty_session.child;
    let child_pid = child.process_id();

    // Channels shared with the socket/state side.
    let (state_tx, state_rx) = tokio::sync::watch::channel(state::StateSnapshot::initial());
    let (events_tx, _) = tokio::sync::broadcast::channel(256);
    let (signals_tx, signals_rx) = tokio::sync::mpsc::channel(256);
    let (exited_tx, exited_rx) = tokio::sync::watch::channel(None::<i32>);
    let (activity_tx, activity_rx) = tokio::sync::watch::channel(std::time::Instant::now());
    let (output_tx, _) = tokio::sync::broadcast::channel(1024);
    let rules = adapter.ruleset(overrides);

    let started_at = chrono::Utc::now().to_rfc3339();
    let cwd = session_cwd;
    let meta = Arc::new(session::SessionMeta {
        harness: harness.to_string(),
        bin: bin.clone(),
        pid,
        child_pid,
        cwd: cwd.clone(),
        started_at: started_at.clone(),
        socket: socket_path.display().to_string(),
        aciddog_run_version: env!("CARGO_PKG_VERSION").to_string(),
        interactive: true,
        capabilities: plan.capabilities,
        agent_name: agent_name.map(str::to_string),
        model: (!model.is_empty()).then(|| model.to_string()),
        subscription: subscription_ref.clone(),
    });

    let attachments = Arc::new(terminal::Attachments::new(
        Arc::clone(&master),
        Arc::clone(&emu),
    ));
    let shared = session::SessionShared {
        emu: Arc::clone(&emu),
        pty_writer: Arc::clone(&pty_writer),
        meta: Arc::clone(&meta),
        state_rx: state_rx.clone(),
        events_tx: events_tx.clone(),
        signals_tx: signals_tx.clone(),
        exited_rx: exited_rx.clone(),
        adapter: Arc::clone(&adapter),
        output_tx: output_tx.clone(),
        attachments: Arc::clone(&attachments),
        native_session: Arc::clone(&native_session),
    };

    // Hand the handler script live session IO and start its automation
    // thread (if the script defines `automate()`).
    adapter.bind_session(script::host::SessionIoHost {
        emu: Arc::clone(&emu),
        pty_writer: Arc::clone(&pty_writer),
        signals_tx: signals_tx.clone(),
        state_rx: state_rx.clone(),
        exited_rx: exited_rx.clone(),
    });
    let automation = adapter.spawn_automation();

    registry::write(
        dirs,
        &registry::SessionEntry {
            pid,
            harness: harness.to_string(),
            cwd,
            socket: socket_path.display().to_string(),
            started_at,
            aciddog_run_version: env!("CARGO_PKG_VERSION").to_string(),
            model: (!model.is_empty()).then(|| model.to_string()),
            subscription: subscription_ref.clone(),
            agent_name: agent_name.map(str::to_string),
            pinned,
            mail_worker,
            chat,
            chat_id: chat_id.clone(),
        },
    )?;
    let _registry_guard = RegistryGuard {
        dirs: dirs.clone(),
        pid,
    };

    // PTY output feeds the emulator and every attached terminal. The daemon
    // itself never writes terminal bytes to its inherited stdout.
    let pump = {
        let mut reader = pty_session.reader;
        let emu = Arc::clone(&emu);
        let output_tx = output_tx.clone();
        let signals_tx = signals_tx.clone();
        let mut output_errors =
            state::output_errors::OutputErrorDetector::new(rules.output_errors.clone());
        // Separate watermarks: an auth failure and an ordinary error are
        // different conditions and must not consume each other's occurrence.
        let mut auth_errors =
            state::output_errors::OutputErrorDetector::new(rules.auth_errors.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        // Auth first: it latches, and "login expired" also
                        // trips generic error patterns on some harnesses.
                        if let Some(message) = auth_errors.push(&buf[..n]) {
                            tracing::warn!(%message, "provider authentication failed; latching until the login is resolved");
                            let _ = signals_tx.blocking_send(state::StateSignal::Proposal {
                                source: "output:auth".into(),
                                proposed: state::AgentState::Auth,
                                detail: Some(serde_json::json!({
                                    "kind": "auth_required",
                                    "message": message,
                                })),
                            });
                        }
                        if let Some(message) = output_errors.push(&buf[..n]) {
                            let _ = signals_tx.blocking_send(state::StateSignal::Proposal {
                                source: "output:error".into(),
                                proposed: state::AgentState::Error,
                                detail: Some(serde_json::json!({
                                    "kind": "terminal_error",
                                    "message": message,
                                })),
                            });
                        }
                        let seq = emu.lock().unwrap().feed(&buf[..n]);
                        let _ = output_tx.send(terminal::OutputChunk {
                            seq,
                            bytes: buf[..n].to_vec(),
                        });
                        let _ = activity_tx.send(std::time::Instant::now());
                    }
                }
            }
        })
    };

    // child wait on its own thread; result crosses into the async loop.
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = exit_tx.send(status);
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to build tokio runtime")?;

    let status = rt.block_on(async {
        let listener = tokio::net::UnixListener::bind(&socket_path)
            .with_context(|| format!("failed to bind {}", socket_path.display()))?;
        // Register signal handling before signalling readiness: a client may
        // `stop` (SIGTERM) the session the moment the ready byte lands, and
        // the default action would kill the host without running the
        // registry cleanup guard.
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sighup = signal(SignalKind::hangup())?;
        unsafe {
            libc::write(ready_fd, (b"R" as *const [u8; 1]).cast(), 1);
            libc::close(ready_fd);
        }
        tokio::spawn(socket::serve(listener, shared.clone()));
        let engine_params = state::EngineParams {
            rules,
            trust_blocked_from_hooks: plan.trust_blocked_from_hooks,
        };
        tokio::spawn(state::engine_loop(
            engine_params,
            Arc::clone(&emu),
            signals_rx,
            activity_rx,
            state_tx.clone(),
            events_tx.clone(),
        ));
        if let Some(activation) = task_activation.clone() {
            tokio::spawn(taskbridge::run(taskbridge::Bridge {
                activation,
                agent_id: task_agent_id.clone(),
                meta: task_meta.clone(),
                state_rx: state_rx.clone(),
                exited_rx: exited_rx.clone(),
                pty_writer: Arc::clone(&pty_writer),
                signals_tx: signals_tx.clone(),
                native_session: Arc::clone(&native_session),
            }));
        }

        tokio::pin!(exit_rx);
        let status = loop {
            tokio::select! {
                _ = sigterm.recv() => forward_sigterm(child_pid),
                _ = sighup.recv() => {
                    // Attachment loss must never terminate the session host.
                }
                status = &mut exit_rx => {
                    break status.context("child wait thread died")??;
                }
            }
        };

        // Tell subscribers before tearing the runtime down.
        let code = status.exit_code() as i32;
        if code != 0 {
            state::publish(
                &state_tx,
                &events_tx,
                state::AgentState::Error,
                "exit",
                Some(serde_json::json!({"exit_code": code})),
            );
        }
        let _ = exited_tx.send(Some(code));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        anyhow::Ok(status)
    })?;

    // Drain remaining output before giving the terminal back.
    let _ = pump.join();
    if let Some(handle) = automation {
        // The automation script observes the exit through its wait loops and
        // unwinds; give it a moment, but the process is exiting anyway.
        let grace = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !handle.is_finished() && std::time::Instant::now() < grace {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
    // A resumed session that failed almost immediately most likely hit a
    // stale native session id (deleted transcript, recreated worktree):
    // retire the recorded id so the next spawn starts fresh instead of
    // failing forever. A freshly captured id means the resume DID load.
    if params.resume_session.is_some()
        && status.exit_code() != 0
        && harness_started.elapsed() < std::time::Duration::from_secs(10)
        && native_session
            .lock()
            .map(|slot| slot.is_none())
            .unwrap_or(false)
        && let Some(act) = &task_activation
        && let (Some(task), Some(definition)) = (&act.task, agent_name)
    {
        tracing::warn!(task = %task, definition = %definition,
            "resumed session died on startup; clearing the stale session id");
        taskbridge::clear_task_session_blocking(task, definition);
    }
    // Task-owned sessions conditionally release their ticket before their
    // registration goes offline; manual task agents only deregister.
    if let Some((id, task)) =
        taskbridge::exit_teardown(task_activation.as_ref(), task_agent_id.as_deref())
    {
        if let Some(task) = task {
            taskbridge::release_task_blocking(id, task);
        }
        taskbridge::deregister_blocking(id);
    }
    if let Some(capture) = chat_log {
        capture.finish(status.exit_code() as i32);
    }
    // Harness fully exited: stop watching first (no sync may race the
    // removal), then sync refreshed tokens back into the subman store and
    // drop the session dir (Drop covers the early-error paths).
    drop(sync_watcher);
    if let Some(mut session) = cred_session {
        session.finish();
    }
    Ok(status.exit_code() as i32)
}

/// The failed child's own error, from the bytes it appended to the shared
/// log (main.rs prints `aciddog-run: error: …` to the daemonized stderr on
/// the way out). Reading from the pre-fork offset keeps concurrent
/// sessions' lines and stale failures out of the answer.
fn child_error(log: &std::path::Path, offset: u64) -> Option<String> {
    use std::io::{Read, Seek};
    let mut file = std::fs::File::open(log).ok()?;
    file.seek(std::io::SeekFrom::Start(offset)).ok()?;
    let mut appended = String::new();
    file.take(64 * 1024).read_to_string(&mut appended).ok()?;
    appended
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("aciddog-run: error: "))
        .map(str::to_string)
}

fn daemonize_stdio(dirs: &Dirs) -> Result<()> {
    use std::os::fd::AsRawFd;
    unsafe {
        if libc::setsid() < 0 {
            return Err(std::io::Error::last_os_error()).context("failed to create daemon session");
        }
    }
    std::fs::create_dir_all(&dirs.state)?;
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log_file())?;
    unsafe {
        if libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) < 0
            || libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) < 0
            || libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO) < 0
        {
            return Err(std::io::Error::last_os_error()).context("failed to detach daemon stdio");
        }
    }
    Ok(())
}

/// Log to a file — stdout/stderr belong to the child's screen.
fn init_logging(dirs: &Dirs) {
    let _ = std::fs::create_dir_all(&dirs.state);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log_file())
    else {
        return;
    };
    let filter = tracing_subscriber::EnvFilter::try_from_env("ACIDDOG_RUN_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file)
        .with_ansi(false)
        .try_init();
}

fn forward_sigterm(pid: Option<u32>) {
    if let Some(pid) = pid {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}
