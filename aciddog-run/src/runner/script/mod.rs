//! wscript integration: harness handlers and expect-style automation are
//! `.wscript` files. Handlers live in `assets/handlers/` (embedded) or
//! `<config>/handlers/<name>.wscript` (user overrides/additions); standalone
//! scripts drive a live session via `aciddog-run script run`.

pub mod adapter;
pub mod host;
pub mod jsonconv;
pub mod loader;
pub mod modules;
pub mod runcmd;
pub mod types;

use wscript::Context;

use host::LateHost;

/// Modules every script context gets: screen/keys/state (via the late-bound
/// host), regex, time, and the stdlib `value`/`json` capability.
fn base_context(host: &LateHost) -> Context {
    Context::new()
        .register_type::<types::Launch>()
        .register_type::<types::EnvVar>()
        .register_type::<types::Plan>()
        .register_type::<types::State>()
        .register_type::<types::Signal>()
        .register_type::<types::Rules>()
        .module(wscript::std_modules::value())
        .module(wscript::std_modules::json())
        .module(modules::re_module())
        .module(modules::time_module())
        .module(modules::screen_module(host))
        .module(modules::keys_module(host))
        .module(modules::state_module(host))
}

/// Context for harness handler scripts: adds launch helpers and filesystem
/// access (handlers read user config files and check install paths).
pub fn handler_context(host: &LateHost) -> Context {
    base_context(host)
        .module(modules::harness_module())
        .module(wscript::std_modules::fs())
}

/// Context for standalone automation scripts (`aciddog-run script run`).
pub fn automation_context(host: &LateHost) -> Context {
    base_context(host)
}

/// Call a no-argument script entry point that returns either `unit` or
/// `Result[unit, string]` — the latter lets scripts compose host calls with
/// `?`. Script-level `Err` and VM faults both come back as the error string.
pub fn call_entry(
    vm: &mut wscript::Vm,
    unit: &wscript::CompiledUnit,
    name: &str,
) -> Result<(), String> {
    let Some((_, sig)) = unit.exports.get(name) else {
        return Err(format!("script does not define `fn {name}()`"));
    };
    if sig.ret == wscript::Type::Unit {
        vm.call_unit::<_, ()>(unit, name, ())
            .map_err(|e| e.to_string())
    } else {
        match vm.call_unit::<_, Result<(), String>>(unit, name, ()) {
            Ok(result) => result,
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Route script `print`/`println` on this thread to tracing — stdout belongs
/// to the harness's screen.
pub fn install_print_hook() {
    wscript::vm::set_print_hook(Some(Box::new(|text, _newline| {
        tracing::info!(target: "script", "{text}");
    })));
}

#[cfg(test)]
mod tests {
    use super::*;
    use wscript::Vm;
    use wscript::std_modules::DynValue;

    /// The whole boundary in one script: Launch in, Plan out, Signal with a
    /// DynValue payload, harness helpers.
    #[test]
    fn boundary_types_cross_both_ways() {
        let ctx = handler_context(&LateHost::new());
        let unit = ctx
            .compile(
                r#"
                use harness

                fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
                    let args = harness::defaulted_args(ctx.user_args, ["--yes"], ["--yes"])
                    Ok(Plan {
                        args: args,
                        env: [EnvVar { name: "FOO", value: ctx.home }],
                        hooks: true,
                        waiting_subagents: false,
                        trust_blocked_from_hooks: true,
                    })
                }

                fn map_hook_event(event: string, payload: Value) -> Option[Signal] {
                    match event {
                        "Stop" => Some(Signal::Propose(State::Idle)),
                        "Notification" => Some(Signal::ProposeDetail(State::Blocked, payload)),
                        "SubagentStop" => Some(Signal::SubagentDelta(-1)),
                        _ => None,
                    }
                }
                "#,
            )
            .expect("boundary script compiles");

        let mut vm = Vm::new(&ctx);
        let launch = types::Launch {
            socket_path: "/tmp/s.sock".into(),
            cache_dir: "/tmp/cache".into(),
            home: "/home/u".into(),
            user_args: vec!["--model".into(), "x".into()],
            model: String::new(),
            prompt: String::new(),
            system_prompt: String::new(),
            system_prompt_mode: "append".into(),
            task_session: false,
            disabled_tools: vec![],
            subscription_provider: String::new(),
            resume_session: String::new(),
        };
        let plan: Result<types::Plan, String> =
            vm.call_unit(&unit, "prepare_launch", (launch,)).unwrap();
        let plan = plan.unwrap();
        assert_eq!(plan.args, vec!["--yes", "--model", "x"]);
        assert_eq!(plan.env[0].name, "FOO");
        assert_eq!(plan.env[0].value, "/home/u");

        let payload = jsonconv::to_dyn(&serde_json::json!({"message": "hi"}));
        let sig: Option<types::Signal> = vm
            .call_unit(
                &unit,
                "map_hook_event",
                ("Notification".to_string(), payload),
            )
            .unwrap();
        let sig = sig
            .unwrap()
            .into_state_signal("hook:test:Notification".into());
        match sig {
            crate::runner::state::StateSignal::Proposal {
                proposed, detail, ..
            } => {
                assert_eq!(proposed, crate::runner::state::AgentState::Blocked);
                assert_eq!(detail.unwrap()["message"], "hi");
            }
            other => panic!("unexpected signal {other:?}"),
        }

        let none: Option<types::Signal> = vm
            .call_unit(
                &unit,
                "map_hook_event",
                ("Bogus".to_string(), DynValue::Null),
            )
            .unwrap();
        assert!(none.is_none());
    }
}
