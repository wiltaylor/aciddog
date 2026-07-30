//! A `HarnessAdapter` backed by a compiled handler script.
//!
//! `Context` and `CompiledUnit` are `Send + Sync`; `Vm` is not, so every
//! entry point spins a fresh per-thread `Vm` (a registry handle clone —
//! cheap, and hook events are low-rate).

use std::sync::Arc;

use anyhow::{Result, anyhow};
use serde_json::Value;
use wscript::{CompiledUnit, Context, Vm};

use crate::config::HarnessOverrides;
use crate::runner::state::StateSignal;
use crate::runner::state::adapter::{HarnessAdapter, LaunchCtx, LaunchPlan};
use crate::runner::state::heuristics::{self, RuleSet};

use super::host::{LateHost, SessionIoHost};
use super::types::{Launch, Plan, Rules, Signal};
use super::{handler_context, install_print_hook, jsonconv, modules};

pub struct ScriptAdapter {
    name: String,
    ctx: Context,
    unit: CompiledUnit,
    host: LateHost,
    has_hook_map: bool,
    has_rules: bool,
    has_automate: bool,
}

impl ScriptAdapter {
    /// Compile a handler script. All type errors — including host API
    /// misuse — surface here, before the harness is spawned.
    pub fn compile(name: &str, source: &str) -> Result<ScriptAdapter, wscript::Error> {
        let host = LateHost::new();
        let ctx = handler_context(&host);
        let unit = ctx.compile(source)?;
        if !unit.exports.contains_key("prepare_launch") {
            return Err(wscript::Error::Signature(format!(
                "handler {name:?} must define `fn prepare_launch(ctx: Launch) -> Result[Plan, string]`"
            )));
        }
        Ok(ScriptAdapter {
            name: name.to_string(),
            has_hook_map: unit.exports.contains_key("map_hook_event"),
            has_rules: unit.exports.contains_key("rules"),
            has_automate: unit.exports.contains_key("automate"),
            ctx,
            unit,
            host,
        })
    }
}

impl HarnessAdapter for ScriptAdapter {
    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        install_print_hook();
        let mut vm = Vm::new(&self.ctx);
        let plan: Result<Plan, String> = vm
            .call_unit(&self.unit, "prepare_launch", (Launch::from(ctx),))
            .map_err(|e| anyhow!("handler {}: prepare_launch failed: {e}", self.name))?;
        plan.map(LaunchPlan::from)
            .map_err(|msg| anyhow!("handler {}: {msg}", self.name))
    }

    fn map_hook_event(&self, event: &str, payload: &Value) -> Option<StateSignal> {
        if !self.has_hook_map {
            return None;
        }
        install_print_hook();
        let mut vm = Vm::new(&self.ctx);
        let signal: Option<Signal> = match vm.call_unit(
            &self.unit,
            "map_hook_event",
            (event.to_string(), jsonconv::to_dyn(payload)),
        ) {
            Ok(sig) => sig,
            Err(e) => {
                // A bad handler degrades to heuristics; it never kills the
                // session.
                tracing::warn!("handler {}: map_hook_event({event}) failed: {e}", self.name);
                return None;
            }
        };
        signal.map(|s| s.into_state_signal(format!("hook:{}:{event}", self.name)))
    }

    fn ruleset(&self, overrides: Option<&HarnessOverrides>) -> RuleSet {
        if self.has_rules {
            install_print_hook();
            let mut vm = Vm::new(&self.ctx);
            match vm.call_unit::<_, Rules>(&self.unit, "rules", ()) {
                Ok(rules) => return heuristics::ruleset_from(&rules, overrides),
                Err(e) => tracing::warn!("handler {}: rules() failed: {e}", self.name),
            }
        }
        heuristics::fallback(overrides)
    }

    fn bind_session(&self, io: SessionIoHost) {
        self.host.bind(Arc::new(io));
    }

    fn spawn_automation(&self) -> Option<std::thread::JoinHandle<()>> {
        if !self.has_automate {
            return None;
        }
        let (ctx, unit, name) = (self.ctx.clone(), self.unit.clone(), self.name.clone());
        std::thread::Builder::new()
            .name(format!("automate-{name}"))
            .spawn(move || {
                modules::allow_blocking();
                install_print_hook();
                let mut vm = Vm::new(&ctx);
                match super::call_entry(&mut vm, &unit, "automate") {
                    Ok(()) => tracing::info!("handler {name}: automate() finished"),
                    // Session exit unwinds wait loops through `?`; that is
                    // the normal way out, not a failure worth alarming on.
                    Err(e) => tracing::info!("handler {name}: automate() ended: {e}"),
                }
            })
            .ok()
    }
}

/// Parity tests for the embedded handlers, ported from the Rust adapters
/// they replaced.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::runner::script::loader::EMBEDDED;
    use crate::runner::state::AgentState;

    fn embedded(name: &str) -> ScriptAdapter {
        let (_, source) = EMBEDDED
            .iter()
            .find(|(n, _)| *n == name)
            .expect("embedded handler");
        ScriptAdapter::compile(name, source).expect("embedded handler compiles")
    }

    fn launch_ctx<'a>(home: &'a Path, cache: &'a Path, args: &'a [String]) -> LaunchCtx<'a> {
        LaunchCtx {
            socket_path: Path::new("/tmp/aciddog-run-test.sock"),
            cache_dir: cache,
            home,
            user_args: args,
            model: "",
            prompt: "",
            system_prompt: "",
            system_prompt_mode: crate::system_prompt::SystemPromptMode::Append,
            task_session: false,
            disabled_tools: &[],
            subscription_provider: "",
            resume_session: "",
        }
    }

    fn plan(adapter: &ScriptAdapter, home: &Path, cache: &Path, args: &[String]) -> LaunchPlan {
        HarnessAdapter::prepare_launch(adapter, &launch_ctx(home, cache, args)).unwrap()
    }

    /// Plan with model/prompt set, for the handler mapping tests.
    fn plan_mp(
        adapter: &ScriptAdapter,
        home: &Path,
        args: &[String],
        model: &str,
        prompt: &str,
    ) -> LaunchPlan {
        let ctx = LaunchCtx {
            socket_path: Path::new("/tmp/aciddog-run-test.sock"),
            cache_dir: home,
            home,
            user_args: args,
            model,
            prompt,
            system_prompt: "",
            system_prompt_mode: crate::system_prompt::SystemPromptMode::Append,
            task_session: false,
            disabled_tools: &[],
            subscription_provider: "",
            resume_session: "",
        };
        HarnessAdapter::prepare_launch(adapter, &ctx).unwrap()
    }

    fn plan_system(
        adapter: &ScriptAdapter,
        home: &Path,
        mode: crate::system_prompt::SystemPromptMode,
    ) -> LaunchPlan {
        plan_system_args(adapter, home, mode, &[])
    }

    fn plan_system_args(
        adapter: &ScriptAdapter,
        home: &Path,
        mode: crate::system_prompt::SystemPromptMode,
        user_args: &[String],
    ) -> LaunchPlan {
        let ctx = LaunchCtx {
            socket_path: Path::new("/tmp/aciddog-run-test.sock"),
            cache_dir: home,
            home,
            user_args,
            model: "",
            prompt: "",
            system_prompt: "Be exact.\nQuote evidence.",
            system_prompt_mode: mode,
            task_session: false,
            disabled_tools: &[],
            subscription_provider: "",
            resume_session: "",
        };
        HarnessAdapter::prepare_launch(adapter, &ctx).unwrap()
    }

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn model_and_prompt_map_per_harness() {
        let tmp = tempfile::tempdir().unwrap();

        // claude: --model + trailing positional prompt (after --settings).
        let p = plan_mp(&embedded("claude"), tmp.path(), &[], "sonnet", "go");
        let i = p.args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(p.args[i + 1], "sonnet");
        assert_eq!(p.args.last().map(String::as_str), Some("go"));

        // codex: --model + trailing positional prompt.
        let p = plan_mp(&embedded("codex"), tmp.path(), &[], "gpt-5", "go");
        let i = p.args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(p.args[i + 1], "gpt-5");
        assert_eq!(p.args.last().map(String::as_str), Some("go"));

        // copilot: --model + `--interactive <prompt>` (interactive mode).
        let p = plan_mp(&embedded("copilot"), tmp.path(), &[], "gpt-5", "go");
        let i = p.args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(p.args[i + 1], "gpt-5");
        let i = p.args.iter().position(|a| a == "--interactive").unwrap();
        assert_eq!(p.args[i + 1], "go");

        // pi/omp: extension flag stays first; --model + trailing prompt.
        for name in ["pi", "omp"] {
            let p = plan_mp(&embedded(name), tmp.path(), &[], "m1", "go");
            let i = p.args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(p.args[i + 1], "m1", "{name}");
            assert_eq!(p.args.last().map(String::as_str), Some("go"), "{name}");
        }
    }

    #[test]
    fn system_prompt_modes_map_per_harness() {
        use crate::system_prompt::SystemPromptMode::{Append, Replace};

        let tmp = tempfile::tempdir().unwrap();
        for name in ["claude", "pi", "omp"] {
            let append = plan_system(&embedded(name), tmp.path(), Append);
            let index = append
                .args
                .iter()
                .position(|arg| arg == "--append-system-prompt")
                .unwrap();
            assert_eq!(append.args[index + 1], "Be exact.\nQuote evidence.");
            let replace = plan_system(&embedded(name), tmp.path(), Replace);
            let index = replace
                .args
                .iter()
                .position(|arg| arg == "--system-prompt")
                .unwrap();
            assert_eq!(replace.args[index + 1], "Be exact.\nQuote evidence.");
        }

        let append = plan_system(&embedded("codex"), tmp.path(), Append);
        assert!(append.args.iter().any(|arg| {
            arg.starts_with("developer_instructions=") && arg.contains("Quote evidence")
        }));
        let replace = plan_system(&embedded("codex"), tmp.path(), Replace);
        let config = replace
            .args
            .iter()
            .find(|arg| arg.starts_with("model_instructions_file="))
            .unwrap();
        let path = config
            .split_once('=')
            .unwrap()
            .1
            .trim_matches('"')
            .to_string();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "Be exact.\nQuote evidence."
        );
    }

    #[test]
    fn explicit_harness_system_prompt_arguments_win() {
        use crate::system_prompt::SystemPromptMode::Append;

        let tmp = tempfile::tempdir().unwrap();
        for name in ["claude", "pi", "omp"] {
            let user = vec!["--system-prompt".into(), "user choice".into()];
            let plan = plan_system_args(&embedded(name), tmp.path(), Append, &user);
            assert_eq!(
                plan.args
                    .iter()
                    .filter(|arg| *arg == "--system-prompt" || *arg == "--append-system-prompt")
                    .count(),
                1,
                "{name}"
            );
        }
        let user = vec!["-c".into(), "developer_instructions=\"user\"".into()];
        let plan = plan_system_args(&embedded("codex"), tmp.path(), Append, &user);
        assert_eq!(
            plan.args
                .iter()
                .filter(|arg| arg.contains("developer_instructions"))
                .count(),
            1
        );
    }

    #[test]
    fn user_model_flag_wins_over_run_model() {
        let tmp = tempfile::tempdir().unwrap();

        let user = vec!["--model".to_string(), "user-pick".to_string()];
        let p = plan_mp(&embedded("claude"), tmp.path(), &user, "other", "");
        assert_eq!(p.args.iter().filter(|a| *a == "--model").count(), 1);
        let i = p.args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(p.args[i + 1], "user-pick");

        // `-m` and `--model=` forms count as user-provided too.
        let user = vec!["-m".to_string(), "user-pick".to_string()];
        let p = plan_mp(&embedded("codex"), tmp.path(), &user, "other", "");
        assert!(!p.args.iter().any(|a| a == "--model"));

        let user = vec!["--model=user-pick".to_string()];
        let p = plan_mp(&embedded("pi"), tmp.path(), &user, "other", "");
        assert_eq!(
            p.args.iter().filter(|a| a.starts_with("--model")).count(),
            1
        );
    }

    #[test]
    fn claude_injects_hooks_settings_and_skip_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let plan = plan(&embedded("claude"), tmp.path(), tmp.path(), &[]);

        assert_eq!(plan.args[0], "--dangerously-skip-permissions");
        assert_eq!(plan.args[plan.args.len() - 2], "--settings");
        let settings: serde_json::Value = serde_json::from_str(plan.args.last().unwrap()).unwrap();
        for event in [
            "Stop",
            "UserPromptSubmit",
            "Notification",
            "PreToolUse",
            "SubagentStop",
        ] {
            let cmd = settings["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(
                cmd.contains(&format!("_hook claude {event}")),
                "hook command for {event}: {cmd}"
            );
            assert_eq!(settings["hooks"][event][0]["hooks"][0]["timeout"], 10);
        }
        assert!(plan.capabilities.hooks);
        assert!(plan.capabilities.waiting_subagents);
        assert!(plan.trust_blocked_from_hooks);
    }

    /// Plan with tool disables (and optional task_session), for the
    /// per-harness disable-mapping tests.
    fn plan_tools(
        adapter: &ScriptAdapter,
        home: &Path,
        args: &[String],
        disabled: &[String],
        task_session: bool,
    ) -> LaunchPlan {
        let ctx = LaunchCtx {
            task_session,
            disabled_tools: disabled,
            ..launch_ctx(home, home, args)
        };
        HarnessAdapter::prepare_launch(adapter, &ctx).unwrap()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn disable_tool_maps_per_harness() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        // claude: one combined --disallowedTools value.
        let p = plan_tools(
            &embedded("claude"),
            home,
            &[],
            &strings(&["WebSearch", "Bash"]),
            false,
        );
        let i = p
            .args
            .iter()
            .position(|a| a == "--disallowedTools")
            .unwrap();
        assert_eq!(p.args[i + 1], "WebSearch,Bash");

        // claude task session: AskUserQuestion appended once.
        let p = plan_tools(
            &embedded("claude"),
            home,
            &[],
            &strings(&["WebSearch", "AskUserQuestion"]),
            true,
        );
        let i = p
            .args
            .iter()
            .position(|a| a == "--disallowedTools")
            .unwrap();
        assert_eq!(p.args[i + 1], "WebSearch,AskUserQuestion");

        // codex: only web_search maps; unknown ids ignored.
        let p = plan_tools(
            &embedded("codex"),
            home,
            &[],
            &strings(&["web_search", "bogus"]),
            false,
        );
        let i = p.args.iter().position(|a| a == "-c").unwrap();
        assert_eq!(p.args[i + 1], "tools.web_search=false");
        assert!(!p.args.iter().any(|a| a.contains("bogus")));
        // user --search wins.
        let user = strings(&["--search"]);
        let p = plan_tools(
            &embedded("codex"),
            home,
            &user,
            &strings(&["web_search"]),
            false,
        );
        assert!(!p.args.iter().any(|a| a.contains("tools.web_search")));

        // copilot: one --excluded-tools=<id> per tool, before --interactive.
        let p = plan_tools(
            &embedded("copilot"),
            home,
            &[],
            &strings(&["shell", "fetch"]),
            false,
        );
        assert!(p.args.iter().any(|a| a == "--excluded-tools=shell"));
        assert!(p.args.iter().any(|a| a == "--excluded-tools=fetch"));

        // pi: comma list via --exclude-tools; user tool flags win.
        let p = plan_tools(
            &embedded("pi"),
            home,
            &[],
            &strings(&["bash", "ask_question"]),
            false,
        );
        let i = p.args.iter().position(|a| a == "--exclude-tools").unwrap();
        assert_eq!(p.args[i + 1], "bash,ask_question");
        let user = strings(&["--tools", "read"]);
        let p = plan_tools(&embedded("pi"), home, &user, &strings(&["bash"]), false);
        assert!(!p.args.iter().any(|a| a == "--exclude-tools"));

        // omp: allowlist complement, only when something is disabled.
        let p = plan_tools(
            &embedded("omp"),
            home,
            &[],
            &strings(&["bash", "web_search"]),
            false,
        );
        let i = p.args.iter().position(|a| a == "--tools").unwrap();
        let kept = &p.args[i + 1];
        assert!(!kept.split(',').any(|t| t == "bash" || t == "web_search"));
        assert!(kept.split(',').any(|t| t == "read"));
        assert!(kept.split(',').any(|t| t == "ask"));
        let p = plan_tools(&embedded("omp"), home, &[], &[], false);
        assert!(!p.args.iter().any(|a| a == "--tools"));
    }

    #[test]
    fn claude_task_session_strips_ask_user_question() {
        let tmp = tempfile::tempdir().unwrap();
        let task_plan = |args: &[String]| {
            let ctx = LaunchCtx {
                task_session: true,
                ..launch_ctx(tmp.path(), tmp.path(), args)
            };
            HarnessAdapter::prepare_launch(&embedded("claude"), &ctx).unwrap()
        };

        // Task sessions are headless: the tool is removed from the toolset.
        let p = task_plan(&[]);
        let i = p
            .args
            .iter()
            .position(|a| a == "--disallowedTools")
            .unwrap();
        assert_eq!(p.args[i + 1], "AskUserQuestion");

        // User-provided disallow list wins; ours is not appended twice.
        let user = vec!["--disallowedTools".to_string(), "WebSearch".to_string()];
        let p = task_plan(&user);
        assert_eq!(
            p.args.iter().filter(|a| *a == "--disallowedTools").count(),
            1
        );

        // Interactive (non-task) sessions keep the tool.
        let p = plan(&embedded("claude"), tmp.path(), tmp.path(), &[]);
        assert!(!p.args.iter().any(|a| a == "--disallowedTools"));
    }

    #[test]
    fn claude_user_settings_hooks_are_appended() {
        let tmp = tempfile::tempdir().unwrap();
        let user = json!({
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mine"}]}]},
            "model": "opus",
        });
        let args = vec!["--settings".to_string(), user.to_string()];
        let plan = plan(&embedded("claude"), tmp.path(), tmp.path(), &args);

        // The user's flag was consumed and re-emitted once, merged.
        assert_eq!(plan.args.iter().filter(|a| *a == "--settings").count(), 1);
        let merged: serde_json::Value = serde_json::from_str(plan.args.last().unwrap()).unwrap();
        assert_eq!(merged["model"], "opus");
        let stop = merged["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "user hook first, ours appended: {stop:?}");
        assert_eq!(stop[0]["hooks"][0]["command"], "mine");
    }

    #[test]
    fn claude_user_settings_file_is_read_and_merged() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, r#"{"model": "opus"}"#).unwrap();
        let args = vec!["--settings".to_string(), file.display().to_string()];
        let plan = plan(&embedded("claude"), tmp.path(), tmp.path(), &args);
        let merged: serde_json::Value = serde_json::from_str(plan.args.last().unwrap()).unwrap();
        assert_eq!(merged["model"], "opus");
        assert!(merged["hooks"]["Stop"].is_array());
    }

    #[test]
    fn claude_invalid_user_settings_fail_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let args = vec!["--settings".to_string(), "{not json".to_string()];
        let err = HarnessAdapter::prepare_launch(
            &embedded("claude"),
            &launch_ctx(tmp.path(), tmp.path(), &args),
        )
        .unwrap_err();
        assert!(err.to_string().contains("not valid JSON"), "{err}");
    }

    #[test]
    fn claude_hook_events_map_like_the_rust_adapter() {
        let adapter = embedded("claude");

        match adapter.map_hook_event("Stop", &json!({})).unwrap() {
            StateSignal::Proposal {
                source, proposed, ..
            } => {
                assert_eq!(source, "hook:claude:Stop");
                assert_eq!(proposed, AgentState::Idle);
            }
            other => panic!("unexpected {other:?}"),
        }

        match adapter
            .map_hook_event("PreToolUse", &json!({"tool_name": "Task"}))
            .unwrap()
        {
            StateSignal::SubagentDelta { delta, .. } => assert_eq!(delta, 1),
            other => panic!("unexpected {other:?}"),
        }
        match adapter
            .map_hook_event("PreToolUse", &json!({"tool_name": "Bash"}))
            .unwrap()
        {
            StateSignal::Proposal { proposed, .. } => assert_eq!(proposed, AgentState::Working),
            other => panic!("unexpected {other:?}"),
        }
        for tool in ["AskUserQuestion", "ExitPlanMode"] {
            match adapter
                .map_hook_event("PreToolUse", &json!({"tool_name": tool}))
                .unwrap()
            {
                StateSignal::Proposal {
                    proposed, detail, ..
                } => {
                    assert_eq!(proposed, AgentState::Blocked, "{tool} blocks on the user");
                    assert_eq!(detail.unwrap()["message"], tool);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        match adapter.map_hook_event("SubagentStop", &json!({})).unwrap() {
            StateSignal::SubagentDelta { delta, .. } => assert_eq!(delta, -1),
            other => panic!("unexpected {other:?}"),
        }

        match adapter
            .map_hook_event("Notification", &json!({"message": "needs you"}))
            .unwrap()
        {
            StateSignal::Proposal {
                proposed, detail, ..
            } => {
                assert_eq!(proposed, AgentState::Blocked);
                assert_eq!(detail.unwrap()["message"], "needs you");
            }
            other => panic!("unexpected {other:?}"),
        }

        // The 60s idle ping confirms idleness; it must not flip a headless
        // session to blocked (that would gate mailbox delivery forever).
        match adapter
            .map_hook_event(
                "Notification",
                &json!({"message": "Claude is waiting for your input"}),
            )
            .unwrap()
        {
            StateSignal::Proposal { proposed, .. } => assert_eq!(proposed, AgentState::Idle),
            other => panic!("unexpected {other:?}"),
        }

        assert!(
            adapter
                .map_hook_event("SomethingElse", &json!({}))
                .is_none()
        );
    }

    #[test]
    fn claude_screen_rules_classify_like_before() {
        let set = embedded("claude").ruleset(None);
        assert_eq!(
            set.classify(&rows(&[
                "✻ Thinking…",
                "Do you want to proceed?",
                "❯ 1. Yes"
            ])),
            Some(AgentState::Blocked),
            "blocked beats busy"
        );
        assert_eq!(
            set.classify(&rows(&["⠹ Reticulating splines… (esc to interrupt)"])),
            Some(AgentState::Working)
        );
        assert_eq!(
            set.classify(&rows(&["", " > ", "? for shortcuts"])),
            Some(AgentState::Idle)
        );
        assert_eq!(set.classify(&rows(&["just some log output"])), None);
    }

    #[test]
    fn claude_declares_login_expiry_as_an_auth_failure() {
        let set = embedded("claude").ruleset(None);
        let mut detector =
            crate::runner::state::output_errors::OutputErrorDetector::new(set.auth_errors.clone());
        assert!(
            detector
                .push("Login expired · Please run /login".as_bytes())
                .is_some(),
            "an expired login must latch the session into `auth`, not a generic error"
        );
        // Ordinary prose must not: a latch costs a human to clear.
        let mut detector =
            crate::runner::state::output_errors::OutputErrorDetector::new(set.auth_errors.clone());
        assert!(
            detector
                .push("I read the login handler and it looks fine".as_bytes())
                .is_none()
        );
    }

    #[test]
    fn shared_auth_patterns_apply_to_every_harness() {
        // The shared list must reach every harness on top of its own `auth`
        // rules — but only for text a harness authors about its own provider
        // session, i.e. a condition carrying a login directive. A bare
        // "401 Unauthorized" used to latch here; see
        // `generic_auth_prose_in_command_output_does_not_latch`.
        for harness in ["claude", "codex", "copilot", "pi", "omp"] {
            let set = embedded(harness).ruleset(None);
            let mut detector = crate::runner::state::output_errors::OutputErrorDetector::new(
                set.auth_errors.clone(),
            );
            assert!(
                detector
                    .push("Invalid API key · Please run /login".as_bytes())
                    .is_some(),
                "{harness} should latch on a harness-authored auth banner"
            );
        }
    }

    /// The reported bug: an agent that merely *prints* auth-error prose — the
    /// stdout of its own tooling, a git failure, a log grep — must not latch
    /// the session into `auth`. A false latch masks the real state of a
    /// healthy agent and costs a human to clear.
    #[test]
    fn generic_auth_prose_in_command_output_does_not_latch() {
        // Verbatim from `aciddog-cli`: what any agent sees when it runs
        // `aciddog status` against an auth-enabled bridge with no token.
        const CLI_401: &str = "error: 401 Unauthorized: unauthorized: invalid credentials \
                               or token — run: aciddog login <user>\r\n";
        let benign = [
            CLI_401,
            "fatal: Authentication failed for 'https://github.com/acme/repo.git'\r\n",
            "curl: (22) The requested URL returned error: 401 Unauthorized\r\n",
            "the test fixture returns 401 Unauthorized so the retry path is covered\r\n",
            "INVALID_API_KEY=set-me in .env.example\r\n",
            "psql: error: connection to server failed: authentication failed for user \"app\"\r\n",
        ];

        let mut sets: Vec<_> = ["claude", "codex", "copilot", "pi", "omp"]
            .iter()
            .map(|h| ((*h).to_string(), embedded(h).ruleset(None)))
            .collect();
        sets.push((
            "fallback".to_string(),
            crate::runner::state::heuristics::fallback(None),
        ));

        for (harness, set) in &sets {
            for text in benign {
                let mut detector = crate::runner::state::output_errors::OutputErrorDetector::new(
                    set.auth_errors.clone(),
                );
                assert_eq!(
                    detector.push(text.as_bytes()),
                    None,
                    "{harness} must not latch on ordinary command output: {text:?}"
                );
            }

            // The whole batch replayed through one detector — a busy session
            // emitting all of it in sequence still keeps its live state.
            let mut detector = crate::runner::state::output_errors::OutputErrorDetector::new(
                set.auth_errors.clone(),
            );
            for text in benign {
                assert_eq!(detector.push(text.as_bytes()), None, "{harness}");
            }
        }
    }

    /// The other half of the trade: the shared list still catches a real
    /// provider failure, because the harness pairs the condition with a
    /// directive to log in again.
    #[test]
    fn harness_authored_auth_banners_still_latch() {
        let banners = [
            // Condition + the directive Claude actually prints.
            "Login expired · Please run /login",
            "Invalid API key · Please run /login",
            // Condition + a directive other than `/login`: the pairing, not
            // the standalone `please run /login` pattern, is what catches it.
            "OAuth token has expired — log in again to continue",
            "Your credit balance is too low; sign in again once topped up",
            // Directive first.
            "Please run /login — the configured credential is an invalid API key",
        ];
        for harness in ["claude", "codex", "copilot", "pi", "omp"] {
            let set = embedded(harness).ruleset(None);
            for banner in banners {
                let mut detector = crate::runner::state::output_errors::OutputErrorDetector::new(
                    set.auth_errors.clone(),
                );
                assert!(
                    detector.push(banner.as_bytes()).is_some(),
                    "{harness} should latch on {banner:?}"
                );
            }
        }

        // Per-harness banners are declared by the handlers and are unchanged.
        let cases = [
            (
                "codex",
                "You are not logged in. Run `codex login` to continue.",
            ),
            ("copilot", "You are not signed in to GitHub."),
        ];
        for (harness, banner) in cases {
            let set = embedded(harness).ruleset(None);
            let mut detector = crate::runner::state::output_errors::OutputErrorDetector::new(
                set.auth_errors.clone(),
            );
            assert!(
                detector.push(banner.as_bytes()).is_some(),
                "{harness} should latch on its own banner {banner:?}"
            );
        }
    }

    #[test]
    fn claude_assistant_prose_does_not_read_as_blocked() {
        let set = embedded("claude").ruleset(None);
        // A headless 24-row session: the response tail sits right above the
        // input box inside the scan window. Dialog-question prose in the
        // reply must not beat the idle footer, or the quiescence recovery
        // never flips the session idle and queued mail is never delivered.
        assert_eq!(
            set.classify(&rows(&[
                "⏺ I'm ready to help you test things. What would you like to try?",
                "─────────────",
                "❯",
                "─────────────",
                "  ⏵⏵ bypass permissions on (shift+tab to cycle)",
            ])),
            Some(AgentState::Idle)
        );
    }

    #[test]
    fn claude_dialog_with_moved_selector_still_blocked() {
        let set = embedded("claude").ruleset(None);
        assert_eq!(
            set.classify(&rows(&["Do you want to proceed?", "  1. Yes", "❯ 2. No"])),
            Some(AgentState::Blocked)
        );
    }

    /// The first-frame gate backstop in `claude.wscript` picks its option by
    /// label. It must never fall back to the highlighted row: the bypass
    /// dialog's default is `1. No, exit`, so answering positionally (or with
    /// a bare Enter) would kill the session instead of unblocking it.
    #[test]
    fn claude_gate_backstop_picks_the_option_by_label() {
        let adapter = embedded("claude");
        let number = |rows: &[&str], label: &str| -> Option<String> {
            let rows: Vec<String> = rows.iter().map(|row| row.to_string()).collect();
            Vm::new(&adapter.ctx)
                .call_unit(&adapter.unit, "option_number", (rows, label.to_string()))
                .expect("option_number")
        };

        // Claude Code 2.1.220's folder-trust gate, verbatim.
        let trust = [
            "Quick safety check: Is this a project you created or one you trust?",
            "❯ 1. Yes, I trust this folder",
            "  2. No, exit",
        ];
        assert_eq!(
            number(&trust, "Yes, I trust this folder").as_deref(),
            Some("1")
        );

        // The bypass acceptance, where the *default* row is the killer.
        let bypass = [
            "WARNING: Claude Code running in Bypass Permissions mode",
            "❯ 1. No, exit",
            "  2. Yes, I accept",
        ];
        assert_eq!(number(&bypass, "Yes, I accept").as_deref(), Some("2"));

        // No labelled row: answer nothing rather than guess.
        assert_eq!(number(&bypass, "Yes, I trust this folder"), None);
        assert_eq!(
            number(
                &["Yes, I accept, sure — but not a selector row"],
                "Yes, I accept"
            ),
            None
        );
    }

    #[test]
    fn codex_capabilities_follow_hooks_installation() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter = embedded("codex");

        let p = plan(&adapter, tmp.path(), tmp.path(), &[]);
        // Both first-frame gates are defaulted away: the approvals/sandbox one
        // and the hook-trust one, whose persisted answer cannot be pre-seeded
        // because its key embeds the session's own hooks.json path.
        assert_eq!(
            p.args,
            vec![
                "--dangerously-bypass-hook-trust",
                "--dangerously-bypass-approvals-and-sandbox",
            ]
        );
        assert!(!p.capabilities.hooks, "no hooks.json → heuristics only");
        assert!(!p.trust_blocked_from_hooks);

        // User args win: neither flag is injected twice.
        let p = plan(
            &adapter,
            tmp.path(),
            tmp.path(),
            &["--dangerously-bypass-hook-trust".to_string()],
        );
        assert_eq!(
            p.args,
            vec![
                "--dangerously-bypass-approvals-and-sandbox",
                "--dangerously-bypass-hook-trust",
            ]
        );

        std::fs::create_dir_all(tmp.path().join(".codex")).unwrap();
        std::fs::write(
            tmp.path().join(".codex/hooks.json"),
            r#"{"hooks": [{"command": "aciddog-run _hook codex Stop"}]}"#,
        )
        .unwrap();
        let p = plan(&adapter, tmp.path(), tmp.path(), &[]);
        assert!(p.capabilities.hooks);
        assert!(p.trust_blocked_from_hooks);

        match adapter.map_hook_event("SessionStart", &json!({})).unwrap() {
            StateSignal::Proposal { proposed, .. } => assert_eq!(proposed, AgentState::Idle),
            other => panic!("unexpected {other:?}"),
        }
        match adapter
            .map_hook_event("PermissionRequest", &json!({}))
            .unwrap()
        {
            StateSignal::Proposal { proposed, .. } => assert_eq!(proposed, AgentState::Blocked),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn copilot_injects_allow_all_once() {
        let tmp = tempfile::tempdir().unwrap();
        let adapter = embedded("copilot");
        let p = plan(&adapter, tmp.path(), tmp.path(), &[]);
        assert_eq!(p.args, vec!["--allow-all"]);
        assert!(!p.capabilities.hooks);

        let user = vec!["--yolo".to_string()];
        let p = plan(&adapter, tmp.path(), tmp.path(), &user);
        assert_eq!(p.args, user, "equivalent user flag suppresses injection");
    }

    #[test]
    fn pi_and_omp_materialize_the_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let user = vec!["--model".to_string(), "x".to_string()];

        let p = plan(&embedded("pi"), tmp.path(), tmp.path(), &user);
        assert_eq!(p.args[0], "-e");
        let ext = std::path::PathBuf::from(&p.args[1]);
        assert!(ext.is_file(), "extension materialized at {}", ext.display());
        assert!(std::fs::read_to_string(&ext).unwrap().contains("state"));
        assert_eq!(&p.args[2..], &user[..]);
        assert!(p.capabilities.hooks);
        assert!(!p.trust_blocked_from_hooks);

        let p = plan(&embedded("omp"), tmp.path(), tmp.path(), &[]);
        assert_eq!(p.args[0], "--hook");
    }

    /// Plan with a subscription provider set (pi/omp model scoping).
    fn plan_sub(
        adapter: &ScriptAdapter,
        home: &Path,
        args: &[String],
        model: &str,
        provider: &str,
    ) -> LaunchPlan {
        let ctx = LaunchCtx {
            socket_path: Path::new("/tmp/aciddog-run-test.sock"),
            cache_dir: home,
            home,
            user_args: args,
            model,
            prompt: "",
            system_prompt: "",
            system_prompt_mode: crate::system_prompt::SystemPromptMode::Append,
            task_session: false,
            disabled_tools: &[],
            subscription_provider: provider,
            resume_session: "",
        };
        HarnessAdapter::prepare_launch(adapter, &ctx).unwrap()
    }

    #[test]
    fn pi_and_omp_scope_models_to_the_subscription_provider() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["pi", "omp"] {
            // Bare model ids get provider-qualified: they would otherwise
            // resolve credential-blind across every provider the tool knows.
            let p = plan_sub(
                &embedded(name),
                tmp.path(),
                &[],
                "gpt-5.6-luna",
                "openai-codex",
            );
            let i = p.args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(p.args[i + 1], "openai-codex/gpt-5.6-luna", "{name}");

            // Already-qualified ids pass through untouched.
            let p = plan_sub(&embedded(name), tmp.path(), &[], "zai/glm-5.2", "anthropic");
            let i = p.args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(p.args[i + 1], "zai/glm-5.2", "{name}");

            // No model: nothing injected — pi/omp's own startup default is
            // credential-aware, and the workspace only carries the
            // subscription's OAuth token.
            let p = plan_sub(&embedded(name), tmp.path(), &[], "", "anthropic");
            assert!(!p.args.iter().any(|a| a.starts_with("--model")), "{name}");

            // User model flags win.
            let user = vec!["--model".to_string(), "user-pick".to_string()];
            let p = plan_sub(&embedded(name), tmp.path(), &user, "other", "anthropic");
            assert_eq!(
                p.args.iter().filter(|a| *a == "--model").count(),
                1,
                "{name}"
            );
            let i = p.args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(p.args[i + 1], "user-pick", "{name}");

            // No subscription: bare model stays bare (single-login flow).
            let p = plan_sub(&embedded(name), tmp.path(), &[], "m1", "");
            let i = p.args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(p.args[i + 1], "m1", "{name}");
        }
    }

    /// Plan with a resume-session id set (task hand-backs).
    fn plan_resume(adapter: &ScriptAdapter, home: &Path, args: &[String], id: &str) -> LaunchPlan {
        let ctx = LaunchCtx {
            socket_path: Path::new("/tmp/aciddog-run-test.sock"),
            cache_dir: home,
            home,
            user_args: args,
            model: "",
            prompt: "",
            system_prompt: "",
            system_prompt_mode: crate::system_prompt::SystemPromptMode::Append,
            task_session: false,
            disabled_tools: &[],
            subscription_provider: "",
            resume_session: id,
        };
        HarnessAdapter::prepare_launch(adapter, &ctx).unwrap()
    }

    #[test]
    fn every_harness_resumes_a_previous_session() {
        let tmp = tempfile::tempdir().unwrap();

        // claude: --resume <uuid>.
        let p = plan_resume(&embedded("claude"), tmp.path(), &[], "sess-uuid-1");
        let i = p.args.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(p.args[i + 1], "sess-uuid-1");

        // codex: the `resume <uuid>` subcommand goes in front; the injected
        // bypass flag and everything else stay behind it.
        let p = plan_resume(&embedded("codex"), tmp.path(), &[], "sess-uuid-1");
        assert_eq!(p.args[0], "resume");
        assert_eq!(p.args[1], "sess-uuid-1");
        assert!(
            p.args
                .iter()
                .any(|a| a == "--dangerously-bypass-approvals-and-sandbox")
        );

        // copilot: --session-id <id> resumes by exact id.
        let p = plan_resume(&embedded("copilot"), tmp.path(), &[], "sess-uuid-1");
        let i = p.args.iter().position(|a| a == "--session-id").unwrap();
        assert_eq!(p.args[i + 1], "sess-uuid-1");

        // pi: --session-id <id> resumes the exact project session (or
        // recreates it when the file is gone — resume-or-create).
        let p = plan_resume(&embedded("pi"), tmp.path(), &[], "sess-uuid-1");
        let i = p.args.iter().position(|a| a == "--session-id").unwrap();
        assert_eq!(p.args[i + 1], "sess-uuid-1");

        // omp: --resume <id>.
        let p = plan_resume(&embedded("omp"), tmp.path(), &[], "sess-uuid-1");
        let i = p.args.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(p.args[i + 1], "sess-uuid-1");
    }

    #[test]
    fn user_session_flags_beat_resume_session() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, user_flag) in [
            ("claude", "--continue"),
            ("copilot", "--continue"),
            ("pi", "--continue"),
            ("omp", "--continue"),
        ] {
            let user = vec![user_flag.to_string()];
            let p = plan_resume(&embedded(name), tmp.path(), &user, "sess-uuid-1");
            assert!(
                !p.args.iter().any(|a| a == "sess-uuid-1"),
                "{name}: {:?}",
                p.args
            );
        }
        // codex: an explicit `resume` positional or --last wins.
        for user_args in [vec!["resume".to_string()], vec!["--last".to_string()]] {
            let p = plan_resume(&embedded("codex"), tmp.path(), &user_args, "sess-uuid-1");
            assert!(!p.args.iter().any(|a| a == "sess-uuid-1"), "{:?}", p.args);
        }
    }
}
