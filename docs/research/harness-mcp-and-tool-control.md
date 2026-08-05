# Harness MCP support and tool control

Research for [#44](https://github.com/wiltaylor/aciddog/issues/44), a child of the map
[#42](https://github.com/wiltaylor/aciddog/issues/42). Feeds the toolbox's MCP surface and
the runner's tool-control facet.

**Question.** For each of the six harnesses — claude code, codex, copilot cli, pi, omp,
opencode — how can an agent's available tools be controlled, and how does it consume MCP?
Specifically: MCP transports and per-session vs global config; whether *built-in* tools can
be disabled or allow-listed and at what granularity; whether there is a mode where the
harness's **only** tools come from an external MCP endpoint; and what is reported about
tool calls that an external monitor could consume.

**Method.** Primary sources only: official documentation, upstream source, and — decisively
— the binaries themselves, all six of which are installed on the research machine. Where a
binary's `--help` and the vendor's website disagree, the binary wins and the discrepancy is
flagged. Every claim carries a source. **Absence is stated explicitly**, because absence is
what constrains the design.

**Versions pinned at research time (2026-08-05).** Verified with `--version`:

| Harness | Version | Binary |
| --- | --- | --- |
| claude code | `2.1.222` | `claude` |
| codex | `codex-cli 0.146.0` | `codex` |
| copilot cli | `GitHub Copilot CLI 1.0.78` | `copilot` |
| pi | `0.80.2` | `pi` (`@earendil-works/pi-coding-agent`) |
| omp | `omp/17.2.4` | `omp` (`@oh-my-pi/pi-coding-agent`) |
| opencode | `1.18.10` | `opencode` (`sst/opencode`) |

---

## Executive summary — the five findings that matter for a gating chokepoint

1. **"Only tools from an external MCP endpoint" is achievable on three harnesses with
   confidence, on two more probably, and on one not at all.** Confirmed: claude code
   (`--tools ""` — empirically verified to yield `"tools":[]`), opencode
   (`permission: {"*": "deny", "srv_*": "allow"}` — a pattern opencode's own built-in agents
   use), and codex (`[features] shell_tool = false` genuinely unregisters the handler).
   Probable but unverified: pi (`--no-builtin-tools`, documented, but MCP itself must come
   from a user-written extension) and omp (`--no-tools`, source-derived and undocumented).
   Not confirmed at all: copilot cli.
2. **copilot cli is the blocker.** It has **no `--disable-builtin-tools` flag** (the
   similarly named `--disable-builtin-mcps` disables built-in *MCP servers*). The only
   candidate is `--available-tools` with an MCP-only list, and **whether MCP tool names are
   valid `--available-tools` values is stated by no GitHub source**. This is the sharpest
   gap in the matrix.
3. **Codex now has a Claude-Code-shaped hook system** with `PreToolUse` /
   `PermissionRequest` veto, deliberately compatible down to matcher aliases (`Bash`,
   `Write`, `Edit`). The archive's belief that codex offers only a `tools.web_search`
   toggle is **stale by a wide margin**.
4. **The whole pi family — pi, omp, opencode — has no external command-hook.** Their
   `tool_call` / `tool.execute.before` interception is *in-process JavaScript/TypeScript*
   that blocks by returning `{block: true}` or throwing. An external monitor must ship a
   shim extension or plugin into the harness. omp is the partial exception: its ACP
   permission gate and RPC `host_tool_call` are genuinely out-of-process — but the ACP gate
   covers only `bash`/`edit`/`delete`/`move`, excludes MCP tools entirely, and is **skipped
   under `yolo`, which is omp's default approval mode**.
5. **pi has no MCP client, by explicit design.** Not "undocumented" — its own README says
   "**No MCP.**" MCP reaches pi only through a user-written extension. omp, its fork, added
   a full MCP client — and **omp also imports MCP config from claude, codex, gemini,
   opencode, cursor, windsurf and vscode**, so a server registered for one harness silently
   appears in omp.

---

## claude code

Version `2.1.222`. Docs at `code.claude.com/docs/en/`.

### MCP servers and transports

Four transports: **HTTP** (streamable-http, `"type": "http"`), **SSE** (`"type": "sse"`,
deprecated), **stdio** (`"type": "stdio"`), and **WebSocket** (`"type": "ws"`, JSON-only —
no CLI flag). Source: <https://code.claude.com/docs/en/mcp>.

Configured via `claude mcp add [--transport http|sse|stdio]`, `claude mcp add-json`, or by
editing files. Three scopes with precedence local > project > user:

| Scope | File | Shared |
| --- | --- | --- |
| local | `~/.claude.json` (per-project section) | no |
| project | `.mcp.json` at project root | yes, committed |
| user | `~/.claude.json` | no |

Source: <https://code.claude.com/docs/en/mcp>.

### Per-session MCP config — **yes, and it is exclusive**

```
--mcp-config <configs...>   Load MCP servers from JSON files or strings (space-separated)
--strict-mcp-config         Only use MCP servers from --mcp-config, ignoring all other
                            MCP configurations
```

Verbatim from `claude --help` on v2.1.222; also
<https://code.claude.com/docs/en/cli-reference>. Two things worth noting:

- `--mcp-config` accepts **inline JSON strings**, not just file paths — so a runner can
  inject a toolbox endpoint without writing a temp file.
- `--strict-mcp-config` **without** `--mcp-config` loads *no* MCP servers at all. The CLI
  reference states this explicitly as the way to deny MCP tools.

Related session-scoped flags: `--settings <file-or-json>` (also accepts inline JSON, and
overrides matching keys in settings files for this session only) and `--setting-sources
user,project,local` (choose which settings files load at all).

### Disabling built-in tools — **`--tools ""` removes every one**

This is the flag the archive did not know about. From `claude --help` v2.1.222:

```
--tools <tools...>   Specify the list of available tools from the built-in set. Use ""
                     to disable all tools, "default" to use all tools, or specify tool
                     names (e.g. "Bash,Edit,Read").
```

Documented at <https://code.claude.com/docs/en/cli-reference>, which adds: *"The flag
doesn't affect MCP tools; to deny those too, use `--disallowedTools "mcp__*"`, or pass
`--strict-mcp-config` without `--mcp-config` so no MCP servers load."*

**Verified empirically.** Running

```
claude -p "say ok" --model haiku --tools "" --strict-mcp-config \
  --output-format stream-json --verbose
```

emits an init event containing `"tools":[]` and `"mcp_servers":[]`. Not "tools present but
denied" — the array is genuinely empty, including `EndConversation`, which the docs say
`""` removes only when no MCP tools remain
(<https://code.claude.com/docs/en/tools-reference>).

The other two levers are separate and coarser/finer:

- `--allowedTools` / `--disallowedTools` (also spelled `--allowed-tools` /
  `--disallowed-tools`) take comma- or space-separated **permission rules**, not just
  names. A bare tool name in `--disallowedTools` removes the tool from context entirely;
  `"*"` removes every tool and `"mcp__*"` removes every MCP tool; a *scoped* rule such as
  `Bash(rm *)` leaves the tool available and denies only matching calls
  (<https://code.claude.com/docs/en/cli-reference>).
- `permissions.allow` / `.ask` / `.deny` / `.defaultMode` in `settings.json`, with the same
  rule syntax: `Bash(npm run *)`, `Read(./secrets/**)`, `Edit(/src/**)`,
  `WebFetch(domain:example.com)`, `Agent(Explore)`, `mcp__<server>__<tool>`
  (<https://code.claude.com/docs/en/settings#permission-rule-syntax>).

So claude code distinguishes **three** states cleanly: *not offered to the model*
(`--tools`, bare-name deny), *offered but call-gated* (scoped rules, `--permission-mode`),
and *offered and free* (`--allowedTools`, `bypassPermissions`).

### MCP-only mode — **yes, documented and verified**

`claude --tools "" --strict-mcp-config --mcp-config '<inline json>'` is the exact
incantation. `--tools ""` withholds every built-in; `--strict-mcp-config` discards every
filesystem-discovered server; `--mcp-config` supplies the one endpoint you want. Source:
<https://code.claude.com/docs/en/cli-reference>, plus the empty-tools run above.

Adjacent hardening flags worth knowing: `--bare` (skip hooks, LSP, plugin sync, CLAUDE.md
auto-discovery; sets `CLAUDE_CODE_SIMPLE=1`), `--safe-mode` (disable all customizations
including MCP servers), `--disable-slash-commands`. All from `claude --help` v2.1.222.

### Observability and veto

Three surfaces, and one of them can block:

**Hooks.** Full event list at <https://code.claude.com/docs/en/hooks>: `SessionStart`,
`Setup`, `SessionEnd`, `UserPromptSubmit`, `UserPromptExpansion`, `Stop`, `StopFailure`,
**`PreToolUse`**, **`PostToolUse`**, `PostToolUseFailure`, `PostToolBatch`,
`PermissionRequest`, `PermissionDenied`, `SubagentStart`, `SubagentStop`, `TeammateIdle`,
`TaskCreated`, `TaskCompleted`, `InstructionsLoaded`, `ConfigChange`, `CwdChanged`,
`DirectoryAdded`, `FileChanged`, `WorktreeCreate`, `WorktreeRemove`, `PreCompact`,
`PostCompact`, `Notification`, `MessageDisplay`, `Elicitation`, `ElicitationResult`.

`PreToolUse` receives on stdin `{session_id, prompt_id, transcript_path, cwd,
permission_mode, hook_event_name, tool_name, tool_input, tool_use_id}` and may reply

```json
{"hookSpecificOutput": {"hookEventName": "PreToolUse",
  "permissionDecision": "allow|deny|ask|defer",
  "permissionDecisionReason": "...", "updatedInput": {...}}}
```

or simply `exit 2` with the reason on stderr. Both **block** the call; `updatedInput`
rewrites it. Matchers are exact names, `|`-separated lists, or JS regex when the string
contains other characters; MCP tools are named `mcp__<server>__<tool>` and
`mcp__memory__.*` matches a whole server. Source:
<https://code.claude.com/docs/en/hooks>.

Hooks are configured in `settings.json` under `"hooks"`, via plugins, or in skill/agent
frontmatter — and, **verified here, via `--settings` with an inline JSON string**, which the
hooks page does not mention. Running

```
claude -p "Run the bash command: echo hello" --model haiku --tools "Bash" \
  --strict-mcp-config --permission-mode bypassPermissions \
  --settings '{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
               "command":"echo BLOCKED-BY-INLINE-HOOK >&2; exit 2"}]}]}}'
```

blocks the `Bash` call and the model reports being intercepted by the inline hook. Note this
held **even under `--permission-mode bypassPermissions`** — the hook outranks the permission
mode. This is the cleanest gating story of any harness: a runner can attach a `PreToolUse`
veto for one session without touching the user's `settings.json` at all.

**Stream JSON.** `--output-format stream-json --verbose` in `-p` mode emits JSONL. The
`{"type":"system","subtype":"init"}` line carries the exact `tools` and `mcp_servers`
arrays — a deterministic tool inventory, which is how the archive's `tool_discovery.rs`
enumerated claude's tools. `--include-hook-events` additionally streams every hook
lifecycle event into the same stream; `--include-partial-messages` adds streaming deltas.
All from `claude --help` v2.1.222.

**`--permission-prompt-tool`.** Names an MCP tool to handle permission prompts in
non-interactive mode — i.e. **the permission decision is delegated to an MCP server you
control**. This is the single most relevant feature to a tool-gating chokepoint.
Documented at <https://code.claude.com/docs/en/cli-reference>. Caveats from that page: the
run waits up to `MCP_TIMEOUT` (30 s) for the server to connect, and an `allow` result for a
tool marked as requiring user interaction is converted to a deny.

**Note on the flag's discoverability.** `--permission-prompt-tool` does *not* appear in
`claude --help` output on v2.1.222, but the binary accepts it without error (tested:
`claude -p "hi" --permission-prompt-tool mcp__foo__bar ...` runs normally). It is a hidden
flag. Treat `--help` as an incomplete inventory for this harness.

**Not confirmed:** OTel/telemetry export of tool-call metrics. Claude Code has a `gateway`
subcommand described as "Run the enterprise auth/telemetry gateway" (`claude --help`), but
no per-tool-call metric schema was located.

---

## codex (OpenAI)

Version `codex-cli 0.146.0`. Docs have moved: `developers.openai.com/codex/*` now redirects
to `learn.chatgpt.com/docs/*`, and the repo's `docs/*.md` files are redirect stubs. Source
claims below are pinned to `openai/codex` @ `5d89ab65dc9d4d0c55796c11df112b54157922b4`
(main, 2026-08-05); the published npm build may lag.

### MCP servers and transports

**Two transports only: stdio and streamable HTTP.** The `McpServerTransportConfig` enum has
exactly the `Stdio` and `StreamableHttp` variants
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/config/src/mcp_types.rs#L398-L419>).
**Plain SSE as a user-selectable transport is not confirmed** — there is SSE discovery test
code but no `sse` config variant.

Confirmed from `codex mcp add --help` on the installed 0.146.0:

```
Usage: codex mcp add [OPTIONS] <NAME> (--url <URL> | -- <COMMAND>...)
  --env <KEY=VALUE>              (stdio only)
  --url <URL>                    URL for a streamable HTTP MCP server
  --bearer-token-env-var <ENV_VAR>   (HTTP only)
  --oauth-client-id / --oauth-resource
```

Subcommands: `codex mcp list|get|add|remove|login|logout` (`codex mcp --help`). `add` writes
into `~/.codex/config.toml`. TOML shape:

```toml
[mcp_servers.name]
command = "npx"; args = [...]; env = {...}; env_vars = [...]; cwd = "..."
# or
url = "https://…/mcp"; bearer_token_env_var = "TOKEN"; http_headers = {...}
```

**Per-server tool filtering exists**, which no other harness matches for granularity:
`enabled_tools = [...]` (allowlist), `disabled_tools = [...]` (denylist, applied after),
`enabled = false`, `tool_timeout_sec`, `startup_timeout_sec`, `required = true`,
`omit_tools_from = [...]`, `default_tools_approval_mode = "auto"|"prompt"|"writes"|"approve"`,
and per-tool `[mcp_servers.X.tools.<name>] approval_mode`
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/config/src/mcp_types.rs#L172-L231>).

### Per-session MCP config — three mechanisms

- **`-c` / `--config key=value`** takes a dotted path and parses the value as TOML. CLI
  overrides are the `runtime` layer, the highest-precedence layer in the loader
  (<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/config/src/loader/mod.rs#L96-L108>).
  So `-c 'mcp_servers.toolbox.url="…"'` adds a server for one invocation. The string
  `mcp_servers.` appears as a config-key prefix in the shipped binary, consistent with
  this. *Caveat: no upstream test or doc example asserts `-c mcp_servers.*` specifically —
  the mechanism is a generic dotted-path merge, so this is inference from the loader.*
- **`CODEX_HOME`** relocates the whole config directory — total isolation.
- **`codex exec --ignore-user-config`** skips `$CODEX_HOME/config.toml` entirely while
  keeping auth (confirmed in `codex exec --help` on 0.146.0). Combined with `-c`, this is
  codex's `--strict-mcp-config` equivalent.
- **`-p, --profile <name>`** layers `$CODEX_HOME/<name>.config.toml` (confirmed in `codex
  exec --help`). The legacy `[profiles.<name>]` table and top-level `profile =` are
  **removed and now hard-error**.

Full layer order (low→high): admin → system `/etc/codex/config.toml` → cloud → user →
profile → cwd → tree → repo → runtime.

### Disabling built-in tools — **`shell_tool = false` genuinely removes it**

Toggles moved from the old `[tools]` table into a `[features]` table, exposed on the CLI as
`--enable <FEATURE>` / `--disable <FEATURE>`, documented as equivalent to
`-c features.<name>=true|false` (`codex --help` on 0.146.0).

`[features] shell_tool = false` makes the shell type resolve to `Disabled`, and the
`Disabled` arm of the tool-registry builder is a literal no-op — **no handler is
registered at all**
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/core/src/tools/spec_plan.rs#L859>).
It also forces `unified_exec` off regardless of that flag's own value.

This is the distinction that matters most for design and codex draws it cleanly:

| Want | Use |
| --- | --- |
| Tool **not offered to the model** | `[features] shell_tool=false`, `view_image=false`; `[tools.update_plan] enabled=false`; `web_search="disabled"`. Per-session: `codex --disable shell_tool` |
| Tool offered but **sandboxed** | `--sandbox read-only\|workspace-write\|danger-full-access` |
| Tool offered but **approval-gated** | `approval_policy = "untrusted"\|"on-request"\|"never"`, or the granular form with `sandbox_approval`, `rules`, `skill_approval`, `request_permissions`, `mcp_elicitations` booleans |

`sandbox_mode = "read-only"` still *advertises* the shell tool — it just fails writes. That
is not the same thing as withholding it.

**Not confirmed / absent:** no feature flag or config key gates `apply_patch`. Unlike
`shell_tool`, there appears to be **no way to withhold `apply_patch` from the model's tool
list**. Also: `--full-auto` no longer exists in this version; `--ask-for-approval`/`-a`
survives in the TUI only; `include_apply_patch_tool` and `include_plan_tool` do not exist.

Tool handlers present in source: `shell`, `unified_exec`, `apply_patch`, `plan`,
`view_image`, `mcp`, `mcp_resource`, `request_permissions`, `request_user_input`,
`multi_agents`, `tool_search`, `current_time`, `sleep`, `get_context_remaining`,
`new_context_window`, `list_available_plugins_to_install`, `request_plugin_install`,
`wait_for_environment`.

### MCP-only mode

Reachable in practice but **not a single documented switch**: disable `shell_tool`,
`view_image`, `update_plan` and `web_search` individually, and accept that `apply_patch`
cannot be withheld. Combine with `--ignore-user-config` + `-c mcp_servers.…` for a clean
per-session server set. Note also that **MCP servers are separate processes and are not
covered by codex's shell sandbox** — disabling `shell_tool` removes codex's own execution,
not an MCP server's.

### Codex as an MCP *server*

`codex mcp-server` — "Start Codex as an MCP server (stdio)" (`codex --help` on 0.146.0). It
exposes exactly two tools, `codex` and `codex-reply`, with output schema
`{threadId, content}`
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/mcp-server/src/codex_tool_config.rs#L106-L124>).
`codex mcp serve` does **not** exist at this commit despite the hosted docs mentioning
both spellings.

### Observability and veto — **codex has PreToolUse hooks now**

This is the single biggest correction to the archive. Confirmed two independent ways.

First, from the shipped 0.146.0 binary's embedded source paths:

```
hooks/src/events/session_start.rs      hooks/src/events/pre_tool_use.rs
hooks/src/events/post_tool_use.rs      hooks/src/events/permission_request.rs
hooks/src/events/user_prompt_submit.rs hooks/src/events/session_end.rs
hooks/src/events/compact.rs            hooks/src/events/stop.rs
hooks/src/engine/{dispatcher,discovery,command_runner,schema_loader}.rs
hooks/src/legacy_notify.rs
```

Second, from upstream source and <https://learn.chatgpt.com/docs/hooks.md>. Events:
`PreToolUse`, `PermissionRequest`, `PostToolUse`, `PreCompact`, `PostCompact`,
`SessionStart`, `SessionEnd`, `UserPromptSubmit`, `SubagentStart`, `SubagentStop`, `Stop`.

Configured in `~/.codex/hooks.json`, `~/.codex/config.toml`, `<repo>/.codex/hooks.json`,
`<repo>/.codex/config.toml` — all layers load, higher does not replace lower:

```toml
[[hooks.PreToolUse]]
matcher = "^Bash$"
[[hooks.PreToolUse.hooks]]
type = "command"
command = '/usr/bin/python3 "guard.py"'
timeout = 30
```

stdin payload: `session_id`, `turn_id`, `cwd`, `hook_event_name`, `model`,
`permission_mode`, `tool_name`, `tool_input`, `tool_use_id`, plus
`agent_id`/`agent_type`/`transcript_path`. Three ways to veto: the Claude-shaped
`hookSpecificOutput.permissionDecision = "deny"`, the deprecated `{"decision":"block"}`, or
**exit code 2** with the reason on stderr. `permissionDecision:"allow"` plus `updatedInput`
rewrites the call. Any `deny` beats any `allow`.

**Claude Code compatibility is explicit**: matcher aliases map `Write`/`Edit` →
`apply_patch`, `Agent` → `spawn_agent`, `Bash` → shell — while the payload keeps codex's
canonical name
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/core/src/tools/hook_names.rs>).
A monitor written for one can largely serve both.

**Three fail-open behaviours to design around**, all from upstream `pre_tool_use.rs`:
`permissionDecision: "ask"` is unsupported → the hook is marked failed and **the call
proceeds**; `"allow"` with no `updatedInput` → marked failed, call proceeds; non-JSON
stdout is ignored. And an official caveat worth quoting: *"Some specialized tool paths can
opt out of the default hook path, so treat tool hooks as a useful guardrail, **not a
complete enforcement boundary**."* `write_stdin` into an existing unified-exec session does
not re-run `PreToolUse` (<https://learn.chatgpt.com/docs/hooks.md>).

**Hook trust.** Non-managed command hooks require persisted trust keyed to the hook's
content hash; a changed hook is skipped until re-trusted.
`--dangerously-bypass-hook-trust` overrides this per invocation (confirmed in `codex exec
--help` on 0.146.0). Admins can set `allow_managed_hooks_only = true` in `requirements.toml`
to ignore all user/project/session hooks — relevant if the runner ever wants to be the only
hook author.

**Structured events.** `codex exec --json` prints JSONL (`codex exec --help`). Envelope
types: `thread.started`, `turn.started`, `turn.completed`, `turn.failed`, `item.started`,
`item.updated`, `item.completed`, `error`. Item payloads include `command_execution` (with
`status`) and `mcp_tool_call` (with `status`, `result`, `error`)
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/exec/src/exec_events.rs>).
`--output-schema FILE` constrains only the model's *final response*, not tool calls;
`-o/--output-last-message FILE` writes the last message.

**Session rollouts.** `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl`.
`codex exec --ephemeral` disables persistence.

**`notify`.** The legacy `notify` config key is now a shim over the hooks system. It fires
only on turn-complete, receives its JSON as the final argv argument, and has stdin/stdout/
stderr all set to null with the result ignored — **`notify` cannot block anything**
(<https://github.com/openai/codex/blob/5d89ab65dc9d4d0c55796c11df112b54157922b4/codex-rs/hooks/src/legacy_notify.rs>).

---

## copilot cli

Version `GitHub Copilot CLI 1.0.78`, the `@github/copilot` terminal agent (not the older
`gh copilot` extension). **Important: many of the most useful flags exist only in
`copilot --help` and are absent from docs.github.com.** A doc built from the website alone
would miss the entire automation surface.

### MCP servers and transports

Full MCP client. `copilot mcp add --transport` accepts `stdio` | `http` | `sse` (default
`stdio`); `copilot mcp --help` describes servers as "local (stdio) processes or remote
(HTTP/SSE) endpoints". Source:
<https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers>.

**Naming gotcha:** `--transport stdio` writes `"type": "local"` on disk. The flag vocabulary
is `stdio/http/sse`; the file vocabulary is `local/http/sse`.

Config file locations (from `copilot mcp --help`): user `~/.copilot/mcp-config.json`;
workspace `.mcp.json` **or** `.github/mcp.json` (root `.mcp.json` wins when both exist);
plugin-provided; and the built-in `github-mcp-server`. Top-level key is `mcpServers`, so
`.vscode/mcp.json` (which uses `servers`) is **not** read.

```json
{ "mcpServers": {
    "demo":   { "tools": ["*"], "type": "local", "command": "npx",
                "args": ["-y","some-mcp"], "env": {"FOO":"bar"} },
    "remote1":{ "tools": ["*"], "type": "http",
                "url": "https://mcp.example.com/mcp",
                "headers": {"Authorization":"Bearer x"} } } }
```

CLI subcommands are exactly `copilot mcp add|get|list|remove`. Enable/disable exist only in
the interactive `/mcp` command. Built-in server tuning: `--disable-builtin-mcps`,
`--disable-mcp-server <name>`, `--add-github-mcp-tool`, `--add-github-mcp-toolset`,
`--enable-all-github-mcp-tools`, `--allow-all-mcp-server-instructions` (`copilot --help`).

### Per-session MCP config — yes, but **additive only**

From `copilot --help` v1.0.78, verbatim:

```
--additional-mcp-config <json>   Additional MCP servers configuration as JSON string or
                                 file path (prefix with @) (can be used multiple times;
                                 augments config from ~/.copilot/mcp-config.json for
                                 this session)
```

It **augments**; there is no `--strict-mcp-config` equivalent. To approach a clean set you
must combine it with `--disable-builtin-mcps` and `--disable-mcp-server`, or relocate the
whole config dir with **`COPILOT_HOME`** (`copilot help environment`) — the only config-dir
env var. `XDG_CONFIG_HOME` and `COPILOT_CONFIG_DIR` are **not supported**; `--config-dir`
exists only on `copilot plugins …` subcommands and is deprecated.

### Built-in tool control — two orthogonal layers

From `copilot help permissions`, verbatim: *"Tool availability is controlled via
`--available-tools` and `--excluded-tools`… These filters decide which tools the model can
see. Tool permissions are managed via `--allow-tool`, `--deny-tool`, and
`--allow-all-tools`."*

**Visibility layer** — `--available-tools[=tools...]` ("Only these tools will be available
to the model") and `--excluded-tools[=tools...]` ("These tools will not be available to the
model"). A tool filtered out here cannot be used even if `--allow-tool` names it.

**Permission layer** — `--allow-tool` / `--deny-tool` take `kind(argument)` with exactly
four kinds (`copilot help permissions`):

- `shell(command:*?)` — exact match; `:*` matches on the command *stem*, so `shell(git:*)`
  matches `git push` but not `gitea`.
- `write(path?)` — file-creating/modifying tools **except shell**; relative paths match by
  trailing components.
- `<mcp-server-name>(tool-name?)` — per-server or per-tool.
- `url(domain-or-url?)` — protocol-aware; bare domains default to `https://`.

Deny always beats allow, including over `--allow-all-tools`. Plus `--allow-all-paths`,
`--allow-all-urls`, `--allow-url`/`--deny-url`, `--add-dir`, `--disallow-temp-dir`,
`--allow-all`/`--yolo`, `--no-ask-user` (disables the `ask_user` tool specifically).

**Discrepancy flagged:**
<https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/allowing-tools>
reads as if `read`, `web_fetch`, `web_search` are permission *kinds*; the binary's help
lists only the four above. Treat the docs page as wrong here.

**Built-in tool names are not documented anywhere.** Recovered from the shipped bundle's
alias map and real session logs: `bash`, `powershell`, `stop_bash`, `read_bash`,
`write_bash`, `local_shell`, `view`, `create`, `edit`, `str_replace_editor`, `str_replace`,
`apply_patch`, `grep`, `rg`, `glob`, `search`, `web_fetch`, `web_search`, `task`,
`report_intent`, `update_todo`, `ask_user`, `memory_tool`, `memory_retrieval`,
`read_memory`, `read_agent`, `list_agents`, `delete`, `move`. **This list is
reverse-engineered and neither complete nor guaranteed stable.** The archive's static table
(`shell`, `view`, `create`, `edit`, `str_replace_editor`, `fetch`, `task`, `explore`,
`plan`, `ask_user`) partly disagrees — `shell` vs `bash`, `fetch` vs `web_fetch` — which is
exactly why the archive resorted to asking the model at runtime.

Custom agents can declare a tool allowlist in YAML. The shipped `explore.agent.yaml` in the
package uses `tools: [grep, glob, view]`.

### MCP-only mode — **NOT CONFIRMED, and this is the key gap**

There is **no `--disable-builtin-tools` and no `--no-builtin-tools`** in v1.0.78. The
similarly named `--disable-builtin-mcps` disables built-in *MCP servers*, not built-in
tools. The only candidate mechanism is `--available-tools` with a list containing only MCP
tool names — and **whether MCP tool names are valid `--available-tools` values is not
stated by any GitHub source, nor by `copilot help permissions`.** This is unverified. Any
design that needs copilot reduced to MCP-only must test it first, and have a fallback.

### Persistence gaps

`~/.copilot/settings.json` persists `allowedUrls`, `deniedUrls`, `trustedFolders`,
`logLevel`, `model`, `hooks`, `disableAllHooks`, `subagents.agents.<name>`, `statusLine`
and others (`copilot help config`). Interactive approvals persist to
`~/.copilot/permissions-config.json`. But per
<https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/allowing-tools>,
command-line permission options *"apply only to the current session and aren't written to
permissions-config.json"*, and **no `settings.json` key stores `--allow-tool`/`--deny-tool`
or `--available-tools`/`--excluded-tools` patterns**. To persist them you must wrap the
invocation or use a hook. That is a real absence.

### Observability and veto — the strongest of the six

**Structured JSONL, undocumented on the website.** `--output-format <text|json>` — "json
(JSONL, one JSON object per line)" (`copilot --help`). The schema **ships in the package**
at `schemas/session-events.schema.json`. Envelope:

```json
{"type":"tool.execution_start","data":{…},"id":"<uuid>",
 "timestamp":"<iso8601>","parentId":"<uuid>"}
```

— a causally linked event tree. Tool-relevant types confirmed present in the shipped schema:
`tool.execution_start`, `tool.execution_complete`, `tool.execution_progress`,
`tool.execution_partial_result`, `tool.user_requested`, `hook.start`, `hook.end`,
`subagent.started|completed|failed`, `assistant.turn_start|turn_end|usage`, `session.*`,
`system.message`, `user.message`. Session transcripts use the same schema at
`$COPILOT_HOME/session-state/<session-uuid>.jsonl`.

**Hooks, and they can block.** Events (<https://docs.github.com/en/copilot/reference/hooks-reference>):
`sessionStart`, `sessionEnd`, `userPromptSubmitted`, `userPromptTransformed`,
**`preToolUse`**, **`postToolUse`**, `postToolUseFailure`, `agentStop`, `subagentStart`,
`subagentStop`, `errorOccurred`, `preCompact`, `permissionRequest`, `notification`.

Hook types are `command`, `http`, **and `prompt`** — the `http` type is notable: a hook can
be an HTTP endpoint, which suits a daemon-shaped monitor without a fork per tool call.
`matcher` is a regex anchored as `^(?:PATTERN)$` against `toolName`. `preToolUse` gets
`{sessionId, timestamp, cwd, toolName, toolArgs}` and returns `{permissionDecision:
"allow"|"deny"|"ask", permissionDecisionReason, modifiedArgs}` — so it can both block and
rewrite. `postToolUse` may return `{modifiedResult, additionalContext}`, rewriting what the
model sees.

**copilot's `preToolUse` is fail-CLOSED**, unlike codex's: exit 2, a crash, or any non-zero
exit denies the tool *even if stdout said allow*. Timeouts, however, fail **open**. Under
the cloud agent, `"ask"` degrades to `"deny"`.

Load paths: `.github/hooks/*.json` (repo), `$COPILOT_HOME/hooks/*.json` (user), inline
`hooks` in `settings.json`, plugin `hooks.json`, and machine-wide policy hooks that
`disableAllHooks` cannot switch off. Hooks load at CLI start; mid-session edits do not
apply.

**OpenTelemetry — first class.** `copilot help monitoring`: traces and metrics following
OTel GenAI conventions, span tree `invoke_agent → plan / chat <model> / execute_tool
<tool>`, metrics `gen_ai.execute_tool.duration`, `gen_ai.invoke_agent.tool_calls`,
`github.copilot.tool.call.count`, `github.copilot.tool.call.duration`,
`github.copilot.mcp.server.connection.count`. Enabled via `COPILOT_OTEL_ENABLED=true`,
`OTEL_EXPORTER_OTLP_ENDPOINT`, or `COPILOT_OTEL_FILE_EXPORTER_PATH` (JSON lines to a local
file). `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT=true` adds tool call arguments
and results. **This is the only harness of the six with a documented OTel tool-call metric
surface.**

Logs: `~/.copilot/logs/process-{timestamp}-{pid}.log` plain text (MCP server stderr lands
here), `--log-dir`, `--log-level none|error|warning|info|debug|all|default`.

Headless: `-p/--prompt`, `-s/--silent`, and `--allow-all-tools` is *required* for
non-interactive mode. **Exit codes for `-p` runs are not documented** — neither `--help`
nor the programmatic reference states them.

### Copilot as an MCP server — **no**

No `copilot mcp serve`, no `--mcp-server`. It does serve **ACP** (`--acp`, Agent Client
Protocol) — a client-facing protocol for editors to drive an agent, not a tool-serving
protocol. The `@github/copilot-sdk` (shipped in the package, overridable via
`--extension-sdk-path`) is the programmatic surface you would wrap yourself.

---

## pi

Version `0.80.2` installed; `0.83.0` is latest on npm
(<https://registry.npmjs.org/@earendil-works/pi-coding-agent>). Package
`@earendil-works/pi-coding-agent`, by Mario Zechner (`badlogic`) under the
`earendil-works` org. **Repo: <https://github.com/earendil-works/pi>** — the older
`badlogic/pi-mono` URL 301-redirects there, and the shipped docs still contain stale
`pi-mono` links. Installer/site domain `pi.dev`. **The package ships its own `docs/`
directory**, which is the primary source used below (paths relative to the installed
package; upstream equivalents live at `packages/coding-agent/docs/`).

### MCP — **there is none, by design**

From the package's own `README.md`:

> **No MCP.** Build CLI tools with READMEs (see Skills), or build an extension that adds MCP
> support. [Why?](https://mariozechner.at/posts/2025-11-02-what-if-you-dont-need-mcp/)

And from `docs/usage.md`:

> It intentionally does not include built-in MCP, sub-agents, permission popups, plan mode,
> to-dos, or background bash. You can build or install those workflows as extensions or
> packages, or use external tools such as containers and tmux.

Confirmed negatively at the CLI: `pi --help` on 0.80.2 has **no `mcp` subcommand, no
`--mcp-config`, no MCP flag of any kind**. The `docs/` directory has no `mcp.md`. The
shipped `examples/extensions/` directory (77 examples) contains no MCP bridge.

MCP reaches pi only as an extension someone writes — the README lists "MCP server
integration" among the things extensions *can* do. **The archive's model is correct here**:
`aciddog-pkg/src/pkg/capability.rs` marks `(Pi, Mcp) => Polyfill`, and
`aciddog-pkg/src/pkg/harness/pi.rs` deploys MCP only through a package-provided polyfill
extension. That is still accurate.

### Built-in tool control — **the cleanest flags of any harness**

Verbatim from `pi --help` on 0.80.2:

```
--no-tools, -nt                Disable all tools by default (built-in and extension)
--no-builtin-tools, -nbt       Disable built-in tools by default but keep extension/custom
                               tools enabled
--tools, -t <tools>            Comma-separated allowlist of tool names to enable
                               Applies to built-in, extension, and custom tools
--exclude-tools, -xt <tools>   Comma-separated denylist of tool names to disable
                               Applies to built-in, extension, and custom tools
--extension, -e <path>         Load an extension file (can be used multiple times)
--no-extensions, -ne           Disable extension discovery (explicit -e paths still work)
```

`--no-builtin-tools` is the exact "external tools only" switch — built-ins off,
extension/custom tools kept. pi is the only harness that names this mode directly. Since
pi's MCP would itself be an extension, `--no-builtin-tools` *is* pi's MCP-only mode.

Documented explicitly in `docs/extensions.md` (§ Overriding Built-in Tools) with the literal
comment `# No built-in tools, only extension tools` and the example
`pi --no-builtin-tools -e ./my-extension.ts`.

Granularity is **whole tool only** — there is no argument-scoped rule syntax (no
`bash(git *)` equivalent). **pi has no permission or approval configuration of any kind.**
From the README: *"No permission popups. Run in a container, or build your own confirmation
flow with extensions."* And `docs/security.md`: *"Pi does not include a built-in sandbox."*
Per-call gating is done by an extension or not at all.

**pi's built-in set is exactly seven tools: `read`, `bash`, `edit`, `write`, `grep`, `find`,
`ls`** (`docs/usage.md`). The archive's static table (`bash`, `read`, `edit`, `write`,
`ask_question`) is therefore **wrong on two counts** — it misses `grep`/`find`/`ls`, and
`ask_question` is an *extension* tool, not a built-in (the docs' own example is
`pi --exclude-tools ask_question`, which works because `--exclude-tools` spans built-in,
extension and custom tools alike).

Runtime API for extensions: `pi.getActiveTools()`, `pi.getAllTools()`,
`pi.setActiveTools(names)`; each tool carries `sourceInfo.source` of `builtin` / `sdk` /
extension name (`docs/extensions.md`).

### Observability and veto — **in-process only**

**No shell hooks.** pi's interception is a JavaScript/TypeScript extension API. From
`docs/extensions.md`:

- Extension capability list includes "**Event interception** — Block or modify tool calls,
  inject context, customize compaction".
- `pi.on("tool_call", async (event, ctx) => { … })` fires before a tool runs. "Return values
  from `tool_call` only control blocking via `{ block: true, reason?: string }`."
- Later handlers see mutations by earlier ones; **`tool_call` errors block the tool
  (fail-safe)**.
- Shipped examples: `permission-gate.ts` ("Block dangerous commands"), `protected-paths.ts`
  ("Block writes to specific paths"), `tool-override.ts`, `dynamic-tools.ts`.
- Extensions live in `~/.pi/agent/extensions/`, `.pi/extensions/`, or a pi package.
- Security note from the docs: "Extensions run with your full system permissions and can
  execute arbitrary code."

**Implication for design:** an external monitor cannot observe or veto pi tool calls without
first *installing a shim extension* into the harness that bridges `tool_call` out to a
socket. That is a materially different integration shape from claude/codex/copilot, where a
command hook suffices.

**But there is a supported bridge out of process.** In `--mode rpc`, an extension's
`ctx.ui.confirm()` / `select()` surfaces on stdout as an `extension_ui_request` frame and
**blocks until the client sends `extension_ui_response`** (`{confirmed: true|false}` or
`{cancelled: true}`), with an optional `timeout` auto-resolve. The docs' own example is
titled *"Allow dangerous command?"* with options `["Allow", "Block"]` (`docs/rpc.md`,
§ Extension UI Protocol). So the shim extension can be thin: catch `tool_call`, raise a
confirm, and let the RPC client — the runner — decide. There is still **no protocol-level
approval gate**; `--mode json` alone is observe-only.

**Structured output.** `pi --mode json` emits every session event as JSON lines
(`docs/json.md`). Tool events:

```
{ type: "tool_execution_start";  toolCallId; toolName; args }
{ type: "tool_execution_update"; toolCallId; toolName; args; partialResult }
{ type: "tool_execution_end";    toolCallId; toolName; result; isError }
```

plus `agent_start/end`, `turn_start/end`, `message_start/update/end`, `queue_update`,
`compaction_start/end`, `auto_retry_start/end`. First line is a session header
`{"type":"session","version":3,"id":…,"cwd":…}`.

**`pi --mode rpc`** is a full headless JSON-RPC-over-stdio protocol: commands on stdin,
`{type:"response"}` correlated by `id`, events streamed on stdout (`docs/rpc.md`). Strict
JSONL with LF as the only delimiter — the docs specifically warn that Node's `readline` is
*not* protocol-compliant because it also splits on U+2028/U+2029.

Sessions persist to `~/.pi/agent/sessions/`, organised by working directory, JSONL with a
tree structure (`docs/sessions.md`, format spec in `docs/session-format.md`). Override via
`--session-dir`, `PI_CODING_AGENT_SESSION_DIR`, or `sessionDir` in settings, in that
precedence order. Other env vars: `PI_CODING_AGENT_DIR` (config dir, default `~/.pi/agent`),
`PI_PACKAGE_DIR`, `PI_OFFLINE` (`docs/environment-variables.md`). **There is no
`PI_CONFIG_DIR` in pi** — that name belongs to omp.

**pi as an MCP server:** no. The package `bin` is only `pi`; exports are `.`,
`./rpc-entry`, `./client`. No MCP server code exists in the tree.

---

## omp (oh-my-pi)

Version `omp/17.2.4` installed; `17.2.9` latest on npm, **576 published versions**
(<https://registry.npmjs.org/@oh-my-pi/pi-coding-agent>). Package
`@oh-my-pi/pi-coding-agent`, by Can Bölük. **Repo:
<https://github.com/can1357/oh-my-pi>**, site `omp.sh`.

**omp is a fork of pi**, stated in its own README: *"Fork of Pi by @mariozechner"* and
*"Originally built on Mario Zechner's wonderful Pi, omp adds everything you're missing."*
It restores essentially everything pi deliberately omits — 29 built-in tools vs pi's 7, LSP
+ DAP, subagents, approval modes, plugins/marketplace, ACP, profiles, and **a full MCP
client** — on top of a Rust native core (`@oh-my-pi/pi-natives`). Config root
`~/.omp/agent` (`omp config path`). Distributed as a single ~184 MB compiled binary.

Evidence below is from upstream source at `can1357/oh-my-pi` plus `omp --help`, `omp config
list --json` and strings in the installed 17.2.4 binary.

### MCP — **native client, three transports**

Transports: **`stdio`** (default when `type` omitted), **`http`** (streamable HTTP), and
**`sse`** (legacy, kept for compatibility). `validateServerConfig()` requires `command` for
stdio and `url` for http/sse, and rejects both together
(<https://github.com/can1357/oh-my-pi/blob/main/docs/mcp-config.md>). All three strings are
present in the installed binary.

**Config file locations, highest priority first** — and this is where the archive is wrong.
MCP lives in dedicated `mcp.json` files, **not** in `config.yml`:

- project `.omp/mcp.json`, then `.omp/.mcp.json`
- user `~/.omp/agent/mcp.json`, then `~/.omp/agent/.mcp.json`
- under a named profile the user scope becomes `~/.omp/profiles/<name>/agent/mcp.json`
- project-root fallbacks `mcp.json` / `.mcp.json` (lowest priority)

Source: `packages/coding-agent/src/discovery/mcp-json.ts` and `.../discovery/builtin.ts`.
Corroborated at the installed binary by `omp config list --json`, which carries
`"mcp.enableProjectConfig": {"value": true, "description": "Load .mcp.json/mcp.json from
project root"}` alongside `mcp.renderMarkdownResults`, `mcp.notifications` and
`mcp.notificationDebounceMs`.

The key inside those files is **`mcpServers`**:

```json
{ "mcpServers": {
    "filesystem": { "type": "stdio", "command": "npx",
                    "args": ["-y","@modelcontextprotocol/server-filesystem","/path"],
                    "env": {}, "cwd": "…" },
    "github":     { "type": "http", "url": "https://api.githubcopilot.com/mcp/",
                    "headers": {} },
    "legacy":     { "type": "sse",  "url": "https://example.com/mcp/sse" } },
  "disabledServers": ["github"],
  "enabledServers":  ["tool-owned-server"] }
```

Per-server fields: `enabled`, `timeout` (ms, `0` = off), `requestIdFormat`, `auth` (oauth or
apikey), `oauth` (clientId/secret/redirectUri/callbackPort/…). Secrets support `${VAR}` /
`${VAR:-default}` expansion at discovery, and a per-value `!<shell command>` form (10 s
timeout, cached). Server names are ≤100 chars matching `[a-zA-Z0-9_.:-]`.

**omp imports MCP config from other harnesses**, translated and read-only:
`~/.claude.json`, `~/.claude/mcp.json`, `.claude/.mcp.json`; `~/.codex/config.toml`
`[mcp_servers.*]`; `~/.gemini/settings.json`; `opencode.json`; `~/.cursor/mcp.json`;
`.windsurf/mcp_config.json`; `.vscode/mcp.json`; Claude marketplace plugins. Cross-provider
priority: OMP native → OMP extension packages → Claude Code → Claude plugins & Codex →
Gemini → OpenCode → Cursor/Windsurf → VS Code → root fallback; first definition wins,
duplicates are never merged. **This matters operationally**: a toolbox server dropped into
`~/.claude.json` for claude code will also silently appear in omp.

MCP tools are exposed to the model as **`mcp__<server>_<tool>`**
(`src/mcp/tool-bridge.ts`) — note the *single* underscore before the tool name, unlike
Claude Code's `mcp__server__tool`.

**There is no `omp mcp` CLI subcommand.** Confirmed both in `omp --help` on 17.2.4 and in
`src/cli-commands.ts`. MCP management is an **in-session slash command**:
`/mcp add <name> [--scope project|user] [--url <url>] [-- <command...>]`, plus `list`,
`remove`, `test`, `reauth`, `unauth`, `enable`, `disable`, `reconnect`, `reload`,
`resources`, `prompts`, `notifications`, `smithery-*`.

### Per-session MCP config — **no flag; use a profile or relocate the config root**

From `omp --help` v17.2.4:

```
--config=<value>   Load an extra config.yml-style overlay for this run (repeatable)
--profile=<value>  Use an isolated profile for auth, sessions, settings, and caches
--add-dir=<value>  Add a workspace directory beyond the working directory (repeatable)
--cwd=<value>      Directory to start in (overrides the launch cwd)
```

**`--config` loads a `config.yml`-style *settings* overlay and does not carry MCP servers**
— MCP lives in `mcp.json`. **There is no `--mcp-config` flag.** The working per-run levers
are:

- **`--profile <name>`** (or `OMP_PROFILE`, legacy `PI_PROFILE`) — relocates the whole user
  scope to `~/.omp/profiles/<name>/agent/`, including `mcp.json`. The docs are explicit:
  *"a profile sees **only** its own user-level servers — never the default profile's
  `~/.omp/agent/mcp.json`"*. **This is omp's closest thing to `--strict-mcp-config`**, and
  it is exclusive at the user scope.
- **`PI_CONFIG_DIR`** — "Config root dirname under home (default `.omp`)"
  (<https://github.com/can1357/oh-my-pi/blob/main/docs/environment-variables.md>).
- **`PI_CODING_AGENT_DIR`** — relocates the agent dir for the **default profile only**;
  named profiles ignore it.
- **`--cwd <dir>`** plus a scratch-dir `mcp.json`/`.omp/mcp.json`.
- **`mcp.enableProjectConfig: false`** drops every project-level source; settable per run via
  `--config <overlay.yml>` or `PI_CONFIG_FILES`.
- **`OMP_MCP_TIMEOUT_MS`** — process-wide override taking precedence over every per-server
  `timeout`.

### Built-in tool control

From `omp --help` v17.2.4:

```
--no-tools           Disable all built-in tools
--tools=<value>      Comma-separated list of tools to enable (default: all)
--no-lsp             Disable LSP tools, formatting, and diagnostics
--no-pty             Disable PTY-based interactive bash execution
--no-extensions      Disable extension discovery (explicit -e paths still work)
--hook=<value>       Load a hook/extension file (repeatable)
--auto-approve       Auto-approve all tool calls (skip approval prompts)
--approval-mode=<value>  Override tools.approvalMode for this session
                         (always-ask|write|yolo)
```

**omp has an allowlist (`--tools`) and a nuke (`--no-tools`) but no `--exclude-tools`
denylist and no `--no-builtin-tools`** — a real regression from pi's four-flag set. The
archive's handler (`aciddog-run/assets/handlers/omp.wscript`) works around this by emitting
the *complement* of the disabled set as `--tools`, hardcoding the tool list; the comment
acknowledges the fragility ("drift is fail-safe (new omp tools stay off until refreshed)").
That workaround is still necessary on 17.2.x.

**The built-in set is 29 tools** (`packages/coding-agent/src/tools/builtin-names.ts`):
`read, bash, edit, ast_grep, ast_edit, ask, debug, eval, github, glob, grep, lsp,
inspect_image, browser, computer, checkpoint, rewind, security_scan, task, hub, todo,
web_search, write, memory_edit, retain, recall, reflect, learn, manage_skill`. Plus two
**hidden** built-ins, `yield` and `goal` — "constructible and `--tools`-addressable, but
never part of the default active set". Legacy aliases: `search`→`grep`, `find`→`glob`.
Setting-gated and off by default: `github`, `security_scan`, `generate_image`, `tts`,
`checkpoint`, `rewind`, and the memory tools.

The archive's omp tool list — `read, bash, edit, write, grep, glob, lsp, python, notebook,
inspect_image, browser, task, todo, web_search, ask` — is **partly wrong**: `python` and
`notebook` are not in `BUILTIN_TOOL_NAMES`, and it misses `ast_grep`, `ast_edit`, `debug`,
`eval`, `github`, `computer`, `checkpoint`, `rewind`, `security_scan`, `hub`, and the five
memory/skill tools. Since the archive's handler emits the *complement* of that list, a stale
list silently disables real tools — the failure mode the comment predicted.

**`--tools` is validated against built-ins only.** Names are checked against
`[...BUILTIN_TOOL_NAMES, ...HIDDEN_TOOL_NAMES]` and an unknown name throws
`Unknown tool(s) in --tools: … Valid tools: …` (`src/cli/args.ts`). **You therefore cannot
pass `mcp__server_tool` to `--tools` on the CLI** — though the SDK's `options.toolNames`
*does* accept MCP names.

Per-tool config gates exist in `config.yml` (`src/config/settings-schema.ts`):
`bash.enabled`, `lsp.enabled`, `todo.enabled`, `glob.enabled`, `grep.enabled`,
`ast_grep.enabled`, `ast_edit.enabled`, `debug.enabled`, `computer.enabled`,
`checkpoint.enabled`, `github.enabled`, `web_search.enabled`, `ask.enabled`,
`browser.enabled`, and others.

**Approval config** (<https://github.com/can1357/oh-my-pi/blob/main/docs/approval-mode.md>):

- `tools.approvalMode`: `always-ask` (auto-approve the read tier) / `write` (read + write) /
  **`yolo` — the default, auto-approves everything**.
- `tools.approval.<toolName>`: `allow | deny | prompt`, honoured in every mode, and **the
  keys accept MCP tool names** — the doc's own example is `mcp__filesystem__delete: deny`.
  MCP server tools declare the `write` tier.
- `bash.patterns`: ordered command rules (`deny` absolute, `prompt`, `allow`), with built-in
  safety overrides for `rm -rf /`, fork bombs, fetch-then-exec, `/etc/passwd`, shutdown.

So omp *does* have argument-scoped gating — but only for `bash`, via `bash.patterns`, and
only in config, not on the CLI. That approval gating persists to config, where copilot's
does not. **The default being `yolo` is a trap** for anyone assuming gating is on.

### MCP-only mode — **plausible via `--no-tools`, but source-derived and unconfirmed**

`--no-tools` sets `options.toolNames = []`; in `sdk.ts` the empty array is truthy, so the
active built-in set empties, while MCP tools arrive as *custom* tools and are force-activated
through the `alwaysInclude` list regardless of the `toolNames` filter. Three caveats found in
the same code: `manage_skill`, `learn`, and the `checkpoint`/`rewind` pair are force-pushed
back into the active set when registered; `generate_image` is explicitly gated out under an
empty allowlist; and `createTools` still *constructs* every built-in into the registry, so
with `tools.xdev` on they may remain mounted as `xd://` devices. **This is derived from
reading upstream source, is not documented, and was not verified empirically** (omp needs a
Bun build plus a Rust native addon). Test before relying on it.

### Observability and veto

**Modes.** `--mode=<value>` accepts `text` (default), `json`, `rpc`, `rpc-ui` (`omp --help`),
plus an `omp acp` subcommand — a superset of pi's `text|json|rpc`. `--print-thoughts`
includes thinking blocks in print output; `--max-time 600|10m|1h` caps the run.

`--mode json` emits a session header line then one JSON object per line, with
`message_update` snapshots stripped so transcripts grow linearly (`src/modes/print-mode.ts`).
**There is no `docs/json.md` in omp** — unlike pi, the JSON event schema is documented only
indirectly via `docs/rpc.md`. Treat the exact event names as **unconfirmed** for omp even
though the fork lineage makes pi's `tool_execution_start|update|end` the likely shape.

**RPC** (<https://github.com/can1357/oh-my-pi/blob/main/docs/rpc.md>): NDJSON over stdio,
a `ready` frame advertising `protocolVersion: 1`, `supportedProtocolVersions: [1,2]`,
`maxFrameBytes: 1048576`; opt-in v2 via `negotiate_protocol` for lossless `rpc_chunk`
reassembly. Outbound frame kinds include `response`, `AgentSessionEvent`,
`extension_ui_request`, `host_tool_call`/`host_tool_cancel`, `host_uri_request`,
`subagent_lifecycle`/`subagent_progress`/`subagent_event`, `command_output`,
`session_info_update`, `config_update`. Bundled clients: a TypeScript `RpcClient` and a
Python `omp-rpc` distribution.

**Hooks are extensions, not shell commands.** `docs/hooks.md` is explicit: *"`--hook` is
treated as an alias for `--extension` (CLI paths are merged into
`additionalExtensionPaths`)"*, and JS/TS hook factories discovered via `hookCapability` (e.g.
`.omp/hooks/pre/*.ts`) load as extension modules. **There is no Claude-Code-style
shell-command hook table.** A hook module default-exports `function hook(pi: HookAPI)`.

- **`tool_call`** (pre-execution) returns `{block?: boolean, reason?: string, input?: …}`.
  A handler that **throws fails closed and blocks**. Returned `input` replaces the raw
  execution arguments (not applied to `computer` calls). Ordering: first `block`
  short-circuits, otherwise last wins.
- **`tool_result`** (post-execution) returns `{content, details, isError}` to rewrite output.
- Extensions load from `<cwd>/.omp/extensions`, `~/.omp/agent/extensions` (profile-aware),
  `settings.json#extensions`, and plugin entry points (`docs/extension-loading.md`).

The archive's `capability.rs` comment — *"omp's hook system is JS/TS plugins, not shell
hooks"* — is **correct and remains correct on 17.2.x**.

**Three out-of-process ways to observe or block**, and this is the richest set of the three
pi-family harnesses:

1. **ACP permission gate.** `PERMISSION_REQUIRED_TOOLS = {bash, edit, delete, move}` with
   `PERMISSION_OPTIONS = allow_once | allow_always | reject_once | reject_always`; unknown
   option IDs **fail closed** (`src/session/acp-permission-gate.ts`). Two important limits:
   the gate is **skipped when yolo/auto-approve is active** unless the per-tool policy says
   `prompt`/`deny` — and `tools.approvalMode` defaults to `yolo` — and **MCP tools are not
   in `PERMISSION_REQUIRED_TOOLS`** at all.
2. **RPC dialogs.** A hook/extension's `ctx.ui.confirm/select/input/editor` surfaces as an
   `extension_ui_request` frame and blocks until `extension_ui_response`.
3. **Host tools.** An RPC client can own tool implementations outright via
   `setCustomTools()` / `host_tool_call` / `host_tool_update` / `host_tool_result` /
   `host_tool_cancel` (`docs/rpc.md`). **This is a genuine alternative to MCP for injecting
   external capability** — the runner supplies the tool and executes it itself.

**Other surfaces.** `omp plugin` manages plugins with `--scope user|project`. Sessions at
`~/.omp/agent/sessions/<scope>-<project>-<sha256(cwd)>/<ts>_<sessionId>.jsonl`, blobs at
`~/.omp/agent/blobs/<sha256>`, history DB at `~/.omp/agent/history.db`; files begin with a
fixed 256-byte `type:"title"` slot (`docs/session.md`). Logs at `~/.omp/logs`.

**omp as an MCP server:** no. `src/mcp/` contains client, manager, loader, transports,
tool-bridge and OAuth code but no server implementation, and there is no `mcp` CLI
subcommand. ACP only. (One adjacent exception: the sibling package `@oh-my-pi/mnemopi` — the
memory backend — has an `mcp` subcommand that starts *its* MCP server. That is the memory
store, not the agent.)

---

## opencode

Version `1.18.10`, `github.com/sst/opencode`, docs at `opencode.ai/docs`. Source claims
pinned to commit `66fdd51f0d6db8e47e876721c855ea155043b74c`. **Not present in the archive
at all** — the archive's `HarnessId` enum has five variants and opencode is not one of them,
so every claim here is new ground.

### MCP servers and transports

Two types: **`local`** (stdio) and **`remote`** (HTTP). Config key is `mcp` (not
`mcpServers`), `command` is a single array of exe + args, and the env key is `environment`:

```jsonc
{ "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "my-local-mcp-server": { "type": "local", "command": ["npx","-y","my-mcp-command"],
                             "enabled": true, "environment": {"MY_ENV_VAR": "…"} },
    "my-remote-mcp":       { "type": "remote", "url": "https://my-mcp-server.com",
                             "enabled": true, "headers": {"Authorization": "Bearer …"} } } }
```

Source: <https://opencode.ai/docs/mcp-servers/>; schema `$defs.McpLocalConfig` /
`McpRemoteConfig` at <https://opencode.ai/config.json>, verified locally against the live
schema. **A distinct `sse` vs streamable-HTTP selector is NOT CONFIRMED** — only
`type: "remote"` exists; transport negotiation is internal to the MCP SDK.

Per-server `enabled: false` is supported, and a third accepted shape `{ "enabled": bool }`
alone lets a higher-precedence config flip a server defined lower down without restating it.
OAuth is automatic on 401 with RFC 7591 dynamic client registration; tokens at
`~/.local/share/opencode/mcp-auth.json`.

**MCP tool naming** is `sanitize(server) + "_" + sanitize(tool)` where `sanitize` replaces
`[^a-zA-Z0-9_-]` with `_` — this is why `myserver_*` glob patterns work
(`packages/opencode/src/mcp/catalog.ts`).

CLI: `opencode mcp list|auth|logout|add|debug` (`opencode mcp --help` on 1.18.10).

### Per-session config — **environment variables, not flags**

**There is no `--config` flag.** Global flags on 1.18.10 are only `--help`, `--version`,
`--print-logs`, `--log-level`, `--pure`, plus the server/model/session options.

| Mechanism | Scope |
| --- | --- |
| `OPENCODE_CONFIG=/path/to.json` | whole config, one process |
| `OPENCODE_CONFIG_CONTENT='{…}'` | **inline JSON**, higher precedence than project config |
| `OPENCODE_PERMISSION='{…}'` | permissions only, one process |
| `OPENCODE_CONFIG_DIR=/path` | config directory (agents/plugins/tools) |
| `POST /mcp {name, config}` on a running server | adds an MCP server at runtime |
| `POST /session/:id/message` field `tools: {name: bool}` | per-message (deprecated in favour of session permissions) |

Source: <https://opencode.ai/docs/config/>, <https://opencode.ai/docs/cli/#environment-variables>,
<https://opencode.ai/docs/server/>. Precedence, later overriding earlier: remote
`.well-known/opencode` → global `~/.config/opencode/opencode.json` → `OPENCODE_CONFIG` →
project `opencode.json(c)` → `.opencode` dirs → `OPENCODE_CONFIG_CONTENT` → managed config
files → macOS managed preferences. Configs are **merged, not replaced**.

`opencode run --attach http://localhost:4096 "…"` drives an already-warm server, explicitly
"to avoid MCP server cold boot times on every run" — relevant if the toolbox is expensive to
start.

### Built-in tool control — **`"*": "deny"` then allow-list**

`tools` is now a **deprecated alias** for `permission`. From
<https://opencode.ai/docs/permissions/>: *"As of `v1.1.1`, the legacy `tools` boolean config
is deprecated and has been merged into `permission`."* In an agent's `tools`, `true` ≡
`{"*": "allow"}` and `false` ≡ `{"*": "deny"}`.

The modern form, from <https://opencode.ai/docs/agents/#permissions>:

> Permission keys are matched as wildcard patterns against the underlying tool name, so the
> same syntax works for built-ins, custom tools, and MCP tools — for example
> `"mymcp_*": "deny"` denies every tool from an MCP server.

and

> And you can also use the `*` wildcard to manage permissions for all commands. **Since the
> last matching rule takes precedence, put the `*` wildcard first and specific rules
> after.**

**A denied tool is removed from the tool list sent to the model**, not merely refused —
`permission/index.ts`'s `disabled()` filters the tool list, and `resolveTools` in
`session/llm/request.ts` consumes it. Important subtlety: **hiding happens only when the
last matching rule has `pattern === "*"`.** A rule like `bash: {"*": "deny", "git *":
"allow"}` leaves `bash` *visible* and enforces at call time instead.

Granularity: each permission key takes a bare action (`allow`/`ask`/`deny`) or an object of
`pattern → action`. `read`, `edit`, `glob`, `grep`, `list`, `bash`, `task`,
`external_directory`, `lsp`, `skill` accept the object form; bash patterns match the
*parsed* command:

```json
{ "permission": { "bash": { "*": "ask", "git *": "allow", "rm *": "deny" } } }
```

`~`/`$HOME` expand at the start of a pattern. `task` permission controls which subagents may
be spawned, and a denied subagent is removed from the Task tool description entirely.
Defaults: most `allow`; `doom_loop` and `external_directory` `ask`; `.env` files gated
(**docs say `deny`, source says `ask` — a docs/source discrepancy**).

Built-in tool IDs from `packages/opencode/src/tool/registry.ts`: always `invalid`, `bash`,
`read`, `glob`, `grep`, `edit`, `write`, `task`, `webfetch`, `todowrite`, `websearch`,
`skill`, `apply_patch`; conditionally `question`, `lsp`, `plan_exit`, `execute`. Note there
is **no `patch` tool** (it is `apply_patch`), **no `todoread`**, and **no `list` tool** —
`list` survives only as a permission key. `edit`/`write`/`apply_patch` all collapse onto the
single `edit` permission. A live inventory is available from a running server at
`GET /experimental/tool/ids`.

### MCP-only mode — **yes, and opencode ships one itself**

```json
{ "agent": { "mcp-only": { "mode": "primary",
    "permission": { "*": "deny", "myserver_*": "allow" } } } }
```

This is not speculative: opencode's own built-in `explore` subagent is defined exactly this
way — `{"*": "deny"}` followed by an allowlist — and `compaction`, `title` and `summary`
use a bare `{"*": "deny"}` (`packages/opencode/src/agent/agent.ts`). The docs also give the
global-off/per-agent-on pattern verbatim
(<https://opencode.ai/docs/mcp-servers/#per-agent>):

```json
{ "tools": { "my-mcp*": false },
  "agent": { "my-agent": { "tools": { "my-mcp*": true } } } }
```

Caveat: `Permission.fromConfig` pushes rules in `Object.entries` order and last match wins,
so **key order in the JSON is load-bearing** — `"*"` must come first.

### Agents

Markdown with YAML frontmatter in `~/.config/opencode/agents/` or `.opencode/agents/`
(singular `agent/` still works; subdirectories supported). Fields: `description`
(required), `mode` (`primary`|`subagent`|`all`), `model`, `variant`, `temperature`,
`top_p`, `prompt`, `permission`, `tools` (deprecated), `steps`, `disable`, `hidden`,
`color`, `options`. Agent permissions merge over global with the agent's own block winning.
Built-ins: primary `build`, `plan`; subagents `general`, `explore`; hidden `compaction`,
`title`, `summary`.

### Observability and veto

**Server + SSE.** `opencode serve [--port] [--hostname] [--cors] [--mdns]`, default
`127.0.0.1:4096`, OpenAPI 3.1 at `GET /doc`, optional basic auth via
`OPENCODE_SERVER_PASSWORD`. `GET /event` is a server-sent-events stream; `GET /global/event`
is cross-instance (<https://opencode.ai/docs/server/>).

**Tool activity has no dedicated `tool.*` event on that stream.** It arrives as
`message.part.updated` where `part.type === "tool"`, carrying a `ToolPart` `{id, sessionID,
messageID, callID, tool, state}` with `state` a union of `pending` / `running` /
`completed` / `error`, each with `input`, and `completed` adding `output`, `title`,
`metadata`, timings. Gating is observable via `permission.updated` and `permission.replied`.
Source: the generated SDK `Event` union, `packages/sdk/js/src/gen/types.gen.ts`. (An
internal `session.next.tool.*` family exists in `packages/schema/src/session-event.ts` but
is absent from the published SDK union and the docs — **treat as unstable**.)

**Plugins can block.** `.opencode/plugins/*.js|ts` or `~/.config/opencode/plugins/`, or npm
packages via the `plugin: []` config array. The hook that matters:

```ts
"tool.execute.before"?: (input: {tool, sessionID, callID}, output: {args}) => Promise<void>
"tool.execute.after"?:  (input: {tool, sessionID, callID, args},
                         output: {title, output, metadata}) => Promise<void>
```

**Throwing from `tool.execute.before` blocks the call** — this is the canonical documented
example (<https://opencode.ai/docs/plugins/#env-protection>), and mechanically
`plugin.trigger` awaits each hook before `item.execute(...)`, so a rejection means the tool
never runs. The same gate wraps MCP tools. `output.args` is passed by reference, so a plugin
can also **rewrite** the arguments; `tool.definition` lets it rewrite a tool's description
and parameters before the model sees them.

Like pi/omp, **this is in-process JavaScript, not an external command hook** — an external
monitor needs a shim plugin. Unlike pi/omp, opencode also offers the HTTP server + SSE
stream, so observation (though not veto) is available out-of-process without installing
anything.

Caveat: the `permission.ask` plugin hook is still declared in `@opencode-ai/plugin` but has
**no call site anywhere in the repo** at this commit — apparently vestigial after the
permission rewrite. Use `tool.execute.before` instead. (Evidence is absence-of-call-site, so
strongly indicated rather than positively confirmed.)

**Stream output.** `opencode run --format json` emits NDJSON, one object per line, with
`type` values `tool_use`, `step_start`, `step_finish`, `text`, `reasoning`, `error` and the
full `part` object attached (<https://opencode.ai/docs/cli/#run>). Incompatible with
`--mini`/interactive.

**Logs.** `~/.local/share/opencode/log/` (10 most recent kept); `--print-logs`,
`--log-level DEBUG|INFO|WARN|ERROR`. **OTel:** `experimental.openTelemetry: true` enables
spans for AI SDK calls; tool executions are already wrapped in a `Tool.execute` span with
`tool.name`, `session.id`, `message.id`, `tool.call_id`.

### opencode as an MCP server — **confirmed no**

No `opencode mcp serve`; no import of `@modelcontextprotocol/sdk/server/*` anywhere in
`packages/opencode/src` (the SDK is used client-side only); no docs page. Upstream issues
[#296](https://github.com/sst/opencode/issues/296) and
[#3306](https://github.com/sst/opencode/issues/3306) request it and are open. What exists
instead: the HTTP server + OpenAPI spec + `@opencode-ai/sdk`, and native **ACP**
(`opencode acp`) for editor integration. Third-party CLI-wrapping bridges exist but are not
official.

---

## Comparison table

### MCP consumption

| | claude code | codex | copilot cli | pi | omp | opencode |
| --- | --- | --- | --- | --- | --- | --- |
| MCP client | yes | yes | yes | **NO — by design** | yes | yes |
| stdio | yes | yes | yes (`type: "local"`) | — | yes | yes (`type: "local"`) |
| streamable HTTP | yes | yes | yes | — | yes | yes (`type: "remote"`) |
| SSE | yes (deprecated) | not confirmed | yes | — | yes (legacy, kept) | not confirmed |
| WebSocket | yes (JSON only) | no | no | — | no | no |
| project-scoped file | `.mcp.json` | `.codex/config.toml` | `.mcp.json` / `.github/mcp.json` | — | `.omp/mcp.json`, then root `mcp.json` | `opencode.json(c)` |
| user-scoped file | `~/.claude.json` | `~/.codex/config.toml` | `~/.copilot/mcp-config.json` | — | `~/.omp/agent/mcp.json` | `~/.config/opencode/opencode.json` |
| config key | `mcpServers` | `[mcp_servers.X]` | `mcpServers` | — | `mcpServers` | `mcp` |
| tool name seen by model | `mcp__srv__tool` | server-scoped | server-scoped | — | `mcp__srv_tool` (one underscore) | `srv_tool` |
| imports other harnesses' MCP config | no | no | no | — | **yes** — claude, codex, gemini, opencode, cursor, windsurf, vscode | no |
| per-session flag | `--mcp-config` (file **or inline JSON**) | `-c mcp_servers.…` | `--additional-mcp-config` (JSON or `@file`) | — | **none** (`--config` is settings-only) | `OPENCODE_CONFIG_CONTENT` env (inline JSON) |
| **exclusive** per-session (ignore all other MCP config) | **`--strict-mcp-config`** | `exec --ignore-user-config` / `CODEX_HOME` | **no** (additive only; nearest is `COPILOT_HOME`) | — | **`--profile`** (exclusive at user scope) + `mcp.enableProjectConfig:false` | `OPENCODE_CONFIG` replaces the file, not the merge chain |
| per-server tool filter | via `--disallowedTools mcp__srv__*` | **`enabled_tools`/`disabled_tools` per server** | `tools: ["*"]` in server entry; `<server>(tool)` perms | — | `disabledServers`/`enabledServers`; `tools.approval.mcp__srv__tool` | `"srv_*": "deny"` permission glob |
| MCP management CLI | `claude mcp add/list/…` | `codex mcp add/list/…` | `copilot mcp add/get/list/remove` | — | **slash command only** (`/mcp add`) | `opencode mcp add/list/…` |
| runs *as* an MCP server | `claude mcp serve` (subcommand present) | **`codex mcp-server`** (2 tools) | **no** (ACP only) | no | **no** (ACP only) | **no** (ACP only) |

### Tool control

| | claude code | codex | copilot cli | pi | omp | opencode |
| --- | --- | --- | --- | --- | --- | --- |
| built-in tool count | ~25+ (documented list) | ~18 handlers | ~29 (undocumented) | **7** | **29** (+2 hidden) | 13 |
| disable **all** built-ins | **`--tools ""`** (verified empty) | per-feature: `--disable shell_tool` etc. | **NOT CONFIRMED** — no such flag | **`--no-builtin-tools`** | `--no-tools` | `permission {"*":"deny"}` |
| allow-list built-ins | `--tools "Bash,Read"` | — (feature toggles only) | `--available-tools` | `--tools/-t` | `--tools` (**built-in names only**) | `permission {"*":"deny", …:"allow"}` |
| deny-list built-ins | `--disallowedTools` | `--disable <feature>` | `--excluded-tools` | `--exclude-tools/-xt` | **none** (must emit complement) | `permission {"x":"deny"}` |
| argument-scoped rules | **yes** — `Bash(git *)`, `Read(./s/**)`, `WebFetch(domain:…)` | `approval_policy` + execpolicy `.rules` | **yes** — `shell(git:*)`, `write(path)`, `url(...)` | **no** | `bash.patterns` only, config-file only | **yes** — `bash: {"git *":"allow"}` |
| removed from model's tool list vs call-gated | both, distinct | both, distinct | both, distinct (`--available-tools` vs `--allow-tool`) | removal only | both | both — but hiding needs `pattern === "*"` |
| per-session (not just config file) | yes, all flags | yes, `-c` / `--disable` | yes, all flags | yes, all flags | yes, tool flags; approval via `--approval-mode` | **env vars only, no flag** |
| any approval/permission system at all | yes | yes | yes | **NO — none, by design** | yes, but **defaults to `yolo`** | yes |
| persists to config | `settings.json permissions` | `config.toml` | **NO** — CLI perms are session-only, no settings key | n/a (no permissions) | `tools.approvalMode`, `tools.approval.<tool>`, `bash.patterns` | `opencode.json permission` |
| **MCP-only mode reachable** | **yes, verified** | yes, except `apply_patch` cannot be withheld | **NOT CONFIRMED** | yes (`--no-builtin-tools`), but MCP itself needs an extension | **not confirmed** — `--no-tools` looks right in source, undocumented, untested | **yes, shipped pattern** |

### Tool-call reporting

| | claude code | codex | copilot cli | pi | omp | opencode |
| --- | --- | --- | --- | --- | --- | --- |
| structured stream | `--output-format stream-json` | `exec --json` (JSONL) | `--output-format json` (JSONL) | `--mode json` | `--mode json` | `run --format json` (NDJSON) |
| documented event schema | docs | source `exec_events.rs` | **`schemas/session-events.schema.json` in the package** | `docs/json.md` | **none** — only indirectly via `docs/rpc.md` | SDK `types.gen.ts` |
| deterministic tool inventory | **yes** — init event `tools[]` | — | — | — | — | `GET /experimental/tool/ids` (server) |
| bidirectional RPC | `--input-format stream-json` | `app-server` / `exec-server` | ACP (`--acp`) | **`--mode rpc`** | `--mode rpc`, `rpc-ui`, `acp` | HTTP server + SSE, ACP |
| **external process can VETO a tool call** | **yes** — `PreToolUse` command hook | **yes** — `PreToolUse` command hook | **yes** — `preToolUse` hook, incl. **HTTP type** | only via shim extension + RPC dialog | **yes-ish** — ACP gate (4 tools, skipped under `yolo`), RPC dialogs, host tools | **no** — in-process JS plugin only |
| veto failure mode | exit 2 blocks | **fails OPEN** on `"ask"`, bad `allow`, non-JSON | **fails CLOSED** on non-zero exit; timeouts fail open | throw blocks (fail-safe) | throw blocks; ACP unknown option IDs fail closed | throw blocks |
| rewrite tool args | `updatedInput` | `updatedInput` | `modifiedArgs` | mutate `event.input` in place | hook returns `input` (not for `computer`) | `output.args` by reference |
| runner can *own* the tool implementation | no | no | no | no | **yes** — RPC `host_tool_call`/`setCustomTools()` | no |
| delegate permission to an MCP tool | **`--permission-prompt-tool`** (hidden flag) | no | no | no | no | no |
| OTel tool-call metrics | not confirmed | not confirmed | **yes, documented** (`gen_ai.execute_tool.duration`, …) | no | no | `experimental.openTelemetry` (spans only) |
| session transcript | `~/.claude/projects/…/*.jsonl` | `$CODEX_HOME/sessions/Y/M/D/rollout-*.jsonl` | `$COPILOT_HOME/session-state/*.jsonl` | `~/.pi/agent/sessions/…/*.jsonl` | `~/.omp/agent/sessions/<scope>-<proj>-<sha>/*.jsonl` | `~/.local/share/opencode/log/` |

---

## Where the archive disagrees with upstream

The archive (working tree at the time of research; the `archive/monolith` tag does not yet
exist) was verified claim by claim. Verdicts:

| Archive claim | Location | Verdict |
| --- | --- | --- |
| Harness set is `claude \| codex \| copilot \| pi \| omp` | `aciddog-run/src/cli.rs:31` | **Incomplete.** opencode is the sixth harness in #42 and is absent from the archive entirely. |
| claude: `--disallowedTools` with a combined comma value | `assets/handlers/claude.wscript:138-150` | **Correct but the weaker tool.** `--tools ""` (v2.1.222) does the job in one flag and is verified to empty the list. The archive's per-harness `--disable-tool` mapping predates it. |
| claude MCP deploys to `~/.claude.json` (user) / `.mcp.json` (project) | `pkg/harness/claude.rs:59-70` | **Correct.** |
| codex: "only exposes the web_search toggle; other ids are ignored" | `assets/handlers/codex.wscript:98-104`; `pkg/tools.rs:51` | **Badly stale.** codex 0.146.0 has a `[features]` table with `shell_tool`, `view_image`, `unified_exec` and more, and `--enable`/`--disable` CLI flags. `shell_tool = false` removes the shell handler entirely. |
| codex has no hook/veto surface (implied — the handler only listens to state) | `assets/handlers/codex.wscript` | **Wrong now.** codex 0.146.0 ships `hooks/src/events/{pre_tool_use,post_tool_use,permission_request,session_start,session_end,user_prompt_submit,stop,compact}.rs` with a Claude-compatible deny protocol. |
| copilot: `--excluded-tools=<id>`, one per tool, and `--available-tools` | `assets/handlers/copilot.wscript:34-43` | **Correct.** Both flags exist on 1.0.78 with exactly that meaning. |
| copilot has "no extension surface beyond settings.json" | `pkg/capability.rs:97,106` | **Wrong now.** copilot 1.0.78 has plugins (`copilot plugin`), skills (`copilot skill`), custom agents (`*.agent.md`), and a full hook system (`.github/hooks/*.json`). |
| copilot tool ids `shell, view, create, edit, str_replace_editor, fetch, task, explore, plan, ask_user` | `pkg/tools.rs:53-64` | **Partly wrong.** Recovered names include `bash` (not `shell`) and `web_fetch` (not `fetch`). `explore`/`plan` are agent/mode names, not tools. No authoritative list is published — the archive's decision to fall back to asking the model was sound. |
| pi: MCP/subagents/hooks only via polyfill extensions | `pkg/capability.rs:107`; `pkg/harness/pi.rs:6-8` | **Correct, and stronger than stated.** pi's own README says "**No MCP.**" It is a design position, not a gap. |
| pi tool ids `bash, read, edit, write, ask_question` | `pkg/tools.rs:66-72` | **Wrong.** pi's built-ins are exactly seven — `read, bash, edit, write, grep, find, ls` (`docs/usage.md`). `ask_question` is an *extension* tool, not a built-in. |
| pi: `--exclude-tools` takes a comma list over built-in, extension and custom tools | `assets/handlers/pi.wscript:60-67` | **Correct**, verbatim from `pi --help` 0.80.2. The archive also knows `--tools`, `--no-tools`; it does **not** know `--no-builtin-tools`, which is pi's exact "external tools only" switch. |
| omp: "no exclude flag, only the `--tools` allowlist" | `assets/handlers/omp.wscript:70-92` | **Correct** on 17.2.x. The complement-emitting workaround is still required — and is now actively dangerous, see the next two rows. |
| omp MCP → `mcpServers` merged into `~/.omp/agent/config.yml` | `pkg/harness/omp.rs:47-51` | **Wrong location.** omp reads MCP from dedicated `mcp.json` files: `.omp/mcp.json`, `~/.omp/agent/mcp.json` (profile-aware), and root `mcp.json`/`.mcp.json` — never `config.yml`. The `mcpServers` key name is right; the file is not. |
| omp tool list `read, bash, edit, write, grep, glob, lsp, python, notebook, inspect_image, browser, task, todo, web_search, ask` | `pkg/tools.rs:74-90` | **Wrong.** `BUILTIN_TOOL_NAMES` has 29 entries; `python` and `notebook` are not among them, and the list misses `ast_grep, ast_edit, debug, eval, github, computer, checkpoint, rewind, security_scan, hub, memory_edit, retain, recall, reflect, learn, manage_skill`. Because the handler emits the *complement* of this list as `--tools`, a stale list **silently disables real tools** — exactly the drift the handler's own comment predicted. |
| omp hooks are "JS/TS plugins, not shell hooks (v1: skip)" | `pkg/capability.rs:99,108` | **Correct, and confirmed upstream**: `docs/hooks.md` states `--hook` is an alias for `--extension`. There is no shell-command hook table. |
| Runtime tool discovery must *ask the model* on codex/copilot/pi/omp because only claude reports its tools deterministically | `pkg/tool_discovery.rs:1-10,196-225` | **Still true for codex, copilot, pi, omp.** Now partly avoidable for opencode: a running server answers `GET /experimental/tool/ids`. |

---

## Design implications

Stated plainly, because these are what constrain the toolbox and the runner's tool-control
facet.

1. **"This agent can reach nothing but the toolbox socket" is reachable on five of six
   harnesses, but by five different mechanisms** — a single flag (claude, pi, omp), a set of
   feature toggles (codex), and an agent-scoped permission block (opencode). There is no
   shared shape. A `--disable-tool` style abstraction over "tool ids" — the archive's
   design — is the wrong altitude: it forced the omp handler to hardcode a tool list and
   emit its complement, which is now stale and silently disables real tools. What the runner
   actually needs is a per-harness **"reduce to MCP-only" verb**, plus an optional named-tool
   denylist as a secondary, best-effort facility.
2. **Do not build a shared static tool table.** Two of the archive's five tables are wrong
   against current upstream (copilot, omp) and one more is wrong on pi. The tables that
   *can* be authoritative come from the harness itself: claude's `stream-json` init event,
   opencode's `GET /experimental/tool/ids`, omp's `BUILTIN_TOOL_NAMES`. Everything else must
   be discovered at runtime, which is exactly what `tool_discovery.rs` concluded.
3. **copilot cli is the blocker.** It has the richest observability of the six and the
   weakest reduction story. Confirm empirically whether MCP tool names are accepted by
   `--available-tools` before committing to a design that assumes MCP-only is universal.
4. **A tool-gating chokepoint that runs *outside* the harness works on three of six via
   command hooks** (claude, codex, copilot — copilot additionally offers an **HTTP** hook
   type, which suits a daemon without a fork per tool call). pi, omp and opencode require
   **shipping an in-process JS/TS shim** into the harness. If the toolbox wants uniform veto,
   that shim is a deliverable, not an afterthought — and it makes the package manager's
   polyfill concept load-bearing rather than optional. The shim can be thin: pi and omp both
   surface an extension's `ui.confirm()` as a blocking RPC frame the runner answers.
5. **Fail-open vs fail-closed differs, is not configurable, and is not uniform.** codex's
   `PreToolUse` fails *open* on several malformed-response cases; copilot's fails *closed* on
   non-zero exit but *open* on timeout; pi/omp/opencode block on throw. A monitor that
   crashes therefore silently disarms codex and half-disarms copilot. Design the hook client
   to be trivially reliable, and do not treat "the hook exists" as "the boundary holds" —
   codex's own docs say tool hooks are *"a useful guardrail, not a complete enforcement
   boundary"*.
6. **`--permission-prompt-tool` (claude code only) is the closest thing to the toolbox
   deciding permissions natively** — the harness asks an MCP tool you host whether a call is
   allowed. It is a hidden flag with a 30-second startup timeout and no equivalent on the
   other five. Attractive, but single-harness. **omp's RPC host tools** are the other
   interesting shape: the runner registers tool implementations it executes itself, which is
   an alternative to MCP rather than a gate on it.
7. **Default posture is unsafe on omp.** `tools.approvalMode` defaults to `yolo`, which
   auto-approves everything and skips the ACP permission gate. pi has no permission system
   at all and no sandbox — *"Run in a container"* is its documented answer. Any design that
   assumes a harness arrives gated is wrong for two of six.
8. **MCP servers are outside every harness's sandbox.** codex says so explicitly; it is
   structurally true everywhere, since the server is a separate process. Withholding a
   harness's shell tool does not withhold shell access *through* the toolbox. Whatever the
   toolbox exposes is the real permission surface.
9. **Config leakage is real.** omp reads claude's `~/.claude.json`, codex's `config.toml`,
   opencode's `opencode.json` and four more. A toolbox server registered globally for one
   harness will appear in omp unbidden. Per-session, per-harness config (claude's
   `--mcp-config` + `--strict-mcp-config`, omp's `--profile`) is the only way to be sure what
   an agent can see.

---

## Open questions worth a follow-up ticket

These are the gaps that would change a design decision if resolved:

1. **Does `copilot --available-tools` accept MCP tool names?** If yes, copilot joins the
   MCP-only set. If no, copilot cannot be gated by tool reduction at all and must be gated
   by `preToolUse` hooks instead. One empirical session answers it.
2. **Does `omp --no-tools` leave MCP tools active?** Source says yes with three caveats
   (`manage_skill`/`learn`/`checkpoint`/`rewind` force-reactivate). One empirical session
   answers it.
3. **Can codex's `-c mcp_servers.<name>.url=…` actually register a server?** The loader says
   it should; no upstream test or doc example asserts it.
4. **Does omp's `--mode json` emit pi's `tool_execution_*` event names?** omp ships no
   `docs/json.md`, so this is inference from the fork lineage only.
5. **Do codex and copilot have a per-session hook-injection equivalent** to claude's
   `--settings` inline JSON? codex hooks come from `hooks.json`/`config.toml` on disk with a
   content-hash trust check; copilot's load at CLI start from disk. Neither appears to have
   an inline form, which means the runner must write files — and for codex, register trust.

*(Resolved during this research: claude code's `--settings` **does** accept inline hooks and
they fire; see the claude code section.)*
</content>
</invoke>
