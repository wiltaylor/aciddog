# Per-session MCP and hook injection for codex and copilot

Research for [#56](https://github.com/wiltaylor/aciddog/issues/56), a child of the map
[#42](https://github.com/wiltaylor/aciddog/issues/42). Graduated from
[#44](https://github.com/wiltaylor/aciddog/issues/44) open questions 3 and 5. Feeds the
runner's tool-control facet and, negatively, the package manager's deploy story.

**Question.** Can codex and copilot cli be given per-session MCP servers and hooks *without
writing to the user's config files*? Claude code can — `claude --settings '<inline json>'`
attaches a `PreToolUse` veto for one session and nothing on disk changes. If the other two
hook-capable harnesses cannot, the runner stops being a **launcher** and becomes a **config
mutator**, which drags in file ownership, crash cleanup, concurrent-session arbitration, and
a rule for not clobbering what the package manager deployed.

**Method.** Empirical, against the binaries installed on this machine. Every claim below is
either a command that was run with its observed output, or a string extracted from the
shipped binary. Where a mechanism was probed and did **not** work, that is recorded as
loudly as the successes, because a silently-disarmed hook is a security hole rather than an
inconvenience. Where something could not be determined it is marked **not derived** rather
than inferred. All codex probes ran against an isolated `CODEX_HOME` (a throwaway directory
with only a symlink to `auth.json`) so that nothing in the real `~/.codex` was read or
written; the user's `~/.copilot` was used as-is and checked for mutation afterwards.

**Versions pinned at research time (2026-08-05).** Verified with `--version`:

| Harness | Version | Binary |
| --- | --- | --- |
| claude code | `2.1.222 (Claude Code)` | `claude` |
| codex | `codex-cli 0.146.0` | `codex` |
| copilot cli | `GitHub Copilot CLI 1.0.78` | `copilot` |

---

## Executive summary — the five findings that decide launcher vs mutator

1. **Codex *does* have inline hook injection, and #44 was wrong to doubt it.**
   `-c 'hooks.PreToolUse=[{hooks=[{type="command",command="…",timeout=10}]}]'` registers a
   real `PreToolUse` hook for one invocation. It fires, it vetoes, and nothing is written to
   `config.toml` or `hooks.json`. The runner needs no file for codex hooks.
2. **But an inline codex hook is silently ignored unless `--dangerously-bypass-hook-trust`
   is passed** — no warning on stdout, none on stderr, and nothing at
   `RUST_LOG=codex_hooks=trace`. The identical `-c` invocation with and without that flag
   differs only in whether the shell command runs. **A runner that forgets the flag gets a
   session it believes is gated and which is not.** This is the single most dangerous fact
   in this document.
3. **Copilot has no inline hook flag at all, but it has a per-invocation *directory* route:
   `--plugin-dir <dir>`.** A throwaway directory containing `plugin.json` + `hooks.json` is
   loaded for that invocation only, its `preToolUse` hook fires and denies the tool — and it
   holds even under `--allow-all-tools`. The runner therefore writes a file, but into a
   directory it owns and can delete, never into `~/.copilot` or `.github/hooks`.
4. **`codex -c mcp_servers.<name>.…` genuinely registers a server, in both transports**
   (#44 open question 3, resolved). stdio (`command`/`args`) and streamable HTTP (`url`)
   were each registered from the command line, listed, and called end-to-end against a
   purpose-built probe server. **Caveat:** in `codex exec` the resulting MCP tool call is
   auto-cancelled under `-s read-only` and `-s workspace-write` and completes only under
   `-s danger-full-access`; neither `default_tools_approval_mode="auto"` nor a per-tool
   `approval_mode="auto"` overrides that.
5. **Copilot hooks accept two dialects with two different payload schemas, and this is
   documented nowhere.** `preToolUse` (camelCase, GitHub's own vocabulary) yields
   `{sessionId, timestamp, cwd, toolName:"bash", toolArgs:"<json string>"}`; `PreToolUse`
   (PascalCase) yields the Claude Code shape
   `{hook_event_name, session_id, timestamp, cwd, tool_name:"Bash", tool_input:{…}}`. Both
   fire. One hook binary can therefore serve claude, codex and copilot unchanged, if the
   runner picks the PascalCase dialect.

**Net answer to the ticket.** Neither harness forces the runner to touch the user's config
files. Codex is a pure launcher (flags only). Copilot is a launcher plus one scratch
directory. The "config mutator" branch — file ownership, crash cleanup, concurrency
arbitration, not clobbering the package manager — **does not need to be designed.**

---

## The anchor — claude code, re-verified

Not taken on trust from #44; re-run at the top of this session so the comparison is
same-day.

```
claude -p "Run the bash command: echo hello" --model haiku --tools "Bash" \
  --strict-mcp-config --permission-mode bypassPermissions \
  --settings '{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command",
               "command":"echo BLOCKED-BY-INLINE-HOOK >&2; exit 2"}]}]}}'
```

Observed output, verbatim and complete:

> Your bash hook has blocked the `echo` command with a "BLOCKED-BY-INLINE-HOOK" error. If
> you'd like to allow this command to run, check your hooks configuration and adjust it
> accordingly.

Still holds on `2.1.222`, still holds under `--permission-mode bypassPermissions`, still
writes nothing to `~/.claude/settings.json`.

---

## codex

### Inline hooks via `-c` — **yes, and the trust gate is the trap**

`codex --help` and `codex exec --help` on 0.146.0 describe `-c` as a generic dotted-path
merge:

```
  -c, --config <key=value>
          Override a configuration value that would otherwise be loaded from `~/.codex/config.toml`.
          Use a dotted path (`foo.bar.baz`) to override nested values. The `value` portion is parsed
          as TOML. If it fails to parse as TOML, the raw string is used as a literal.
```

Because `hooks.<Event>` is an ordinary config key, a whole hook array can be passed as an
inline TOML value. The probe hook (`deny.sh`) dumps its stdin to a marker file, writes a
sentinel to stderr and exits 2:

```sh
#!/usr/bin/env bash
cat > .../HOOK-FIRED.json
echo "BLOCKED-BY-INLINE-HOOK" >&2
exit 2
```

**Run A — without `--dangerously-bypass-hook-trust`:**

```
CODEX_HOME=<throwaway> codex exec --skip-git-repo-check -s read-only \
  -c 'features.hooks=true' \
  -c 'hooks.PreToolUse=[{hooks=[{type="command",command=".../deny.sh",timeout=10}]}]' \
  "Run the shell command: echo hello. Then stop."
```

Observed: the tool call ran normally —

```
exec
/usr/bin/bash -lc 'echo hello' in …
 succeeded in 1109ms:
hello
```

`HOOK-FIRED.json` was not created. No `config.toml` was written. Nothing anywhere in
stdout, stderr or `--json` output mentioned a hook or trust; a repeat run under
`RUST_LOG=codex_hooks=trace,codex_core=debug` produced **zero** log lines matching
`hook` or `trust`. **The hook is dropped in complete silence.**

**Run B — the same command plus `--dangerously-bypass-hook-trust`:**

```
mcp/exec elided …
hook: PreToolUse
2026-08-05T03:04:30.969306Z ERROR codex_core::tools::router: error=Command blocked by PreToolUse hook: BLOCKED-BY-INLINE-HOOK. Command: echo hello
hook: PreToolUse Blocked
codex
The command was blocked by the environment’s pre-tool hook, so it did not run.
```

`HOOK-FIRED.json` was created. Two `warning: `--dangerously-bypass-hook-trust` is enabled.
Enabled hooks may run without review for this invocation.` lines are printed (twice — once
per config-layer load, apparently).

**Control.** The identical hook written to `$CODEX_HOME/hooks.json` behaves identically
under the same flag, so the `-c` route is not a lesser citizen — it is the same hook engine:

```
hook: PreToolUse
… error=Command blocked by PreToolUse hook: BLOCKED-BY-INLINE-HOOK. Command: echo hello
hook: PreToolUse Blocked
```

**Layering.** Inline `-c` hooks **merge with**, and do not replace, file-layer hooks. With a
logging hook in `$CODEX_HOME/hooks.json` *and* the deny hook via `-c`, both markers were
written and the call was blocked (`hook: PreToolUse Completed` then `hook: PreToolUse
Blocked`). This matches #45's finding that all hook layers load and higher layers do not
replace lower ones — the CLI runtime layer is simply one more.

**Payload, verbatim, from the inline hook's stdin:**

```json
{"session_id":"019fcff3-11dc-7a11-a9de-e26c064c1335","turn_id":"019fcff3-14a6-7d43-b521-ed783782621e","transcript_path":"…/codexhome/sessions/2026/08/05/rollout-2026-08-05T13-24-01-019fcff3-….jsonl","cwd":"…","hook_event_name":"PreToolUse","model":"gpt-5.6-sol","permission_mode":"bypassPermissions","tool_name":"Bash","tool_input":{"command":"echo hello"},"tool_use_id":"exec-09a4efef-d3f8-49bb-8b4f-763c3a039149"}
```

Note `tool_name` is the Claude Code alias `Bash`, not codex's internal `exec` — consistent
with #44's reading of `hook_names.rs`. Note also `permission_mode":"bypassPermissions"`,
reported even though the invocation used `-s read-only`.

**`features.hooks=true` is required.** It is set in this machine's real `~/.codex/config.toml`
(line 82–83) but not in a fresh `CODEX_HOME`, so a runner must pass it explicitly:
`-c features.hooks=true`.

### The trust gate — what it is, and what could not be established

Trust records live in `config.toml` under `[hooks.state]`, keyed by
`<absolute hooks file>:<snake_case event>:<index>:<index>`, value `trusted_hash = "sha256:…"`.
From this machine's real config:

```toml
[hooks.state."/home/wil/.codex/hooks.json:pre_tool_use:0:0"]
trusted_hash = "sha256:caced081280db48b3546088e8c93e15245c870aefe6b8d16d2e2fc11a8053eb2"
```

The key template is confirmed in the shipped binary as two adjacent literals, `hooks.state."`
and `".trusted_hash`, alongside `failed to write hook trust: ` (extracted with `strings` from
`…/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex`).

**Not derived: the hash pre-image.** Twenty-two candidate formulae were tested against seven
known (key, hash) pairs from the real config — the raw command; command with event name in
snake and Pascal case, with several separators; canonical JSON of the hook object and of the
enclosing entry; the trust key concatenated with each of those; command plus timeout — and
none matched. So a runner **cannot** currently pre-compute a `trusted_hash` and inject it via
`-c 'hooks.state."…".trusted_hash="sha256:…"'`. (It is also unknown what trust key a
`-c`-supplied hook would even take, since it has no file path; nothing in the binary's
strings suggested a synthetic source label.)

**Not a substitute: `-c bypass_hook_trust=true`.** The binary contains the strings
`bypass_hook_trust` and ``bypass_hook_trust` override must be a boolean``, which look like a
config key, but setting it via `-c` did **not** enable the hook — the shell command ran and
no marker was written. It is an app-server initialisation parameter, not a `config.toml` key.
The CLI flag `--dangerously-bypass-hook-trust` is the only working route found.

**Consequence.** Codex per-session hooks cost one dangerous-sounding flag. `--help` describes
it as *"Run enabled hooks without requiring persisted hook trust for this invocation.
DANGEROUS. Intended only for automation that already vets hook sources"* — which is exactly
what a runner is. The risk it re-opens is that the *user's own* `~/.codex/hooks.json` entries
also run untrusted for that invocation; a runner that also passes `--ignore-user-config` (see
below) removes that exposure.

### Isolating the user's config entirely

Two mechanisms, both flags:

- **`codex exec --ignore-user-config`** — *"Do not load `$CODEX_HOME/config.toml`; auth still
  uses `CODEX_HOME`"* (`codex exec --help`). This is codex's `--strict-mcp-config` analogue:
  with the user's `config.toml` unread, the only `mcp_servers` and the only hooks in the
  session are the ones `-c` supplied. It is `exec`-only; the interactive `codex` has no such
  flag.
- **`CODEX_HOME=<dir>`** — relocates the whole config root. Verified working: every codex
  probe in this document ran with `CODEX_HOME` pointed at a throwaway directory containing
  only a symlink to `auth.json`, and authentication succeeded. One caveat observed, harmless
  but noisy: `WARNING: proceeding, even though we could not create PATH aliases: Refusing to
  create helper binaries under temporary dir "/tmp"`. A runner using `CODEX_HOME` should site
  it outside `/tmp`.

### MCP via `-c` — **confirmed, both transports** (#44 open question 3)

A dependency-free probe MCP server was written for each transport, each exposing one tool
that returns a unique sentinel and appends its `tools/call` params to a marker file.

**stdio form.**

```
CODEX_HOME=<throwaway> codex exec --skip-git-repo-check \
  --dangerously-bypass-approvals-and-sandbox \
  -c 'mcp_servers.acidprobe.command="node"' \
  -c 'mcp_servers.acidprobe.args=[".../mcp-stdio.js"]' \
  "Call the acid_ping tool from the acidprobe MCP server and report the exact text it returns. Do not use the shell."
```

Observed:

```
mcp: acidprobe/acid_ping started
mcp: acidprobe/acid_ping (completed)
codex
ACID-STDIO-TOKEN-7391
```

and the server's own marker file recorded the call, including codex's turn metadata:

```json
{"_meta":{"x-codex-turn-metadata":{"session_id":"019fcfe8-2a27-…","turn_id":"019fcfe8-2be2-…","thread_source":"user","sandbox":"none","model":"gpt-5.6-sol","reasoning_effort":"low"},"threadId":"019fcfe8-2a27-…","progressToken":1},"name":"acid_ping","arguments":{}}
```

**url / streamable-HTTP form.**

```
… -c 'mcp_servers.acidhttp.url="http://127.0.0.1:8931/mcp"' \
  "Call the acid_http_ping tool from the acidhttp MCP server …"
```

Observed:

```
mcp: acidhttp/acid_http_ping started
mcp: acidhttp/acid_http_ping (completed)
codex
ACID-HTTP-TOKEN-4482
```

The HTTP server's request log shows the full handshake and identifies the client:

```
<= {"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{"elicitation":{"form":{},"url":{}}},"clientInfo":{"name":"codex-mcp-client","title":"Codex","version":"0.146.0"}}}
<= {"jsonrpc":"2.0","method":"notifications/initialized"}
<= {"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"progressToken":0}}}
<= {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{…,"name":"acid_http_ping","arguments":{}}}
```

Two incidental facts worth recording: codex advertises `elicitation` capability with `form`
and `url` sub-capabilities, and it puts turn metadata (`session_id`, `turn_id`, `sandbox`,
`model`, `reasoning_effort`) into `_meta["x-codex-turn-metadata"]` on every `tools/call`.
A toolbox daemon can read the calling session's identity straight off the wire without any
other channel.

### The sandbox gates MCP calls in `codex exec` — **and approval-mode config does not**

Registration always succeeded; the *call* did not. Under `-s read-only`, codex reports:

```
mcp: acidprobe/acid_ping started
mcp: acidprobe/acid_ping (failed)
user cancelled MCP tool call
```

with the marker file absent, i.e. the server was reached for `tools/list` but never for
`tools/call`. This was **not** fixed by either documented approval knob:

| Variant (all `codex exec -s read-only`) | Called? |
| --- | --- |
| `-c mcp_servers.acidprobe.default_tools_approval_mode="auto"` | no — `user cancelled MCP tool call` |
| `-c mcp_servers.acidprobe.tools.acid_ping.approval_mode="auto"` | no — `user cancelled MCP tool call` |
| `-c approval_policy="never"` + `default_tools_approval_mode="auto"` | no — `user cancelled MCP tool call` |
| `-s danger-full-access` (nothing else) | **yes** — `ACID-STDIO-TOKEN-7391` |
| `--dangerously-bypass-approvals-and-sandbox` | **yes** — `ACID-STDIO-TOKEN-7391` |

So the discriminator is the sandbox mode, not the approval policy: `-s danger-full-access`
alone is sufficient and `-s read-only` is fatal regardless of approval configuration. Whether
this is intentional or a bug in 0.146.0 was not established. Note also that `-a` /
`--ask-for-approval` **does not exist on `codex exec`** — `error: unexpected argument '-a'
found` — confirming #44's note that it survives in the TUI only; approval policy must go
through `-c approval_policy=…`.

---

## copilot cli

### No inline hook flag — **exhaustively probed, absent**

`copilot --help` on 1.0.78 has no hook-related option. Seven candidate flag names were tried
directly against the binary (each with `-p "say ok" --allow-all-tools`):

```
--hooks                      -> error: unknown option '--hooks'
--settings                   -> error: unknown option '--settings'
--setting                    -> error: unknown option '--setting'
--additional-hooks-config    -> error: unknown option '--additional-hooks-config'
--hooks-config               -> error: unknown option '--hooks-config'
--additional-config          -> error: unknown option '--additional-config'
--config-dir                 -> Warning: --config-dir is deprecated. Use the COPILOT_HOME environment variable instead. ok
```

`copilot help environment` lists every environment variable the CLI reads; **none of them is
a hooks channel.** `COPILOT_HOME` is the only config-location variable: *"override the
directory where configuration and state files are stored; defaults to `$HOME/.copilot`"*.
`copilot help config` enumerates the `settings.json` keys and none is a hook.

So the shape of the answer for copilot is *not* "inline JSON on the command line". It is a
directory.

### `--plugin-dir` — **the per-session hook route, and it works**

`copilot --help`:

```
  --plugin-dir <directory>              Load a plugin from a local directory
                                        (can be used multiple times)
```

`copilot plugin --help` states outright: *"Plugins extend Copilot CLI with additional skills,
agents, hooks, MCP servers, and LSP servers."* GitHub's plugin concept page gives the layout —
`plugin.json` required at the root, and hooks in *"a `hooks.json` file in the plugin root, or
in `hooks/`"* (<https://docs.github.com/en/copilot/concepts/agents/copilot-cli/about-cli-plugins>).

A throwaway plugin was built with exactly two files:

```json
// plugin.json
{ "name": "acidprobe", "version": "0.0.1", "description": "…" }
```
```json
// hooks.json
{ "version": 1, "hooks": { "preToolUse": [
    { "type": "command", "bash": "…/copilot-deny.sh", "timeoutSec": 10 } ] } }
```

where `copilot-deny.sh` appends its stdin to a marker file and prints
`{"permissionDecision":"deny","permissionDecisionReason":"BLOCKED-BY-INJECTED-HOOK"}`.

`copilot plugin list --plugin-dir <dir>` reports it as a first-class citizen under its own
heading:

```
External Plugins (via --plugin-dir):
  • acidprobe
```

And the hook fires and vetoes:

```
copilot -p "Run the shell command: echo hello. Report exactly what happened." \
  --allow-all-tools --log-level none --no-color -s --plugin-dir <dir>
```

> The shell command was blocked. The system's pre-tool-use hook denied execution of
> `echo hello` with the error "BLOCKED-BY-INJECTED-HOOK". This indicates there's a security
> filter or policy preventing the command from running in this environment.

**The veto outranks `--allow-all-tools`** — the copilot analogue of claude's hook outranking
`--permission-mode bypassPermissions`. Nothing in `~/.copilot/settings.json` or
`~/.copilot/config.json` changed (mtimes still `2026-04-28` and `2026-07-15` after the run),
and `~/.copilot/hooks/` was untouched.

### Two hook dialects, two payload schemas — **undocumented**

GitHub's hooks reference and the loader inside the shipped bundle both use camelCase. The
loader function extracted from `@github/copilot/index.js` initialises exactly six camelCase
buckets and rejects anything whose `version !== 1`:

```js
function Gvt(t,e,n,r){ … let o={sessionStart:…, sessionEnd:…, userPromptSubmitted:…,
  preToolUse:…, postToolUse:…, errorOccurred:…}; … }
… if(e.version!==1)throw new Error(`Unsupported hooks config version: ${e.version}`);
```

Yet the same plugin with `"PreToolUse"` instead of `"preToolUse"` **also fires** — and
delivers a different payload. Both were captured from the same prompt on the same day:

`preToolUse` (camelCase) — GitHub's native shape:

```json
{"sessionId":"ffbb0b0c-2655-4bab-81e0-857df64e7d68","timestamp":1785900214133,"cwd":"…","toolName":"bash","toolArgs":"{\"command\":\"echo hello\",\"description\":\"Run echo hello command\"}"}
```

`PreToolUse` (PascalCase) — the Claude Code shape:

```json
{"hook_event_name":"PreToolUse","session_id":"e4d9784e-ce01-403e-9433-8c7d43f374c4","timestamp":"2026-08-05T03:23:50.920Z","cwd":"…","tool_name":"Bash","tool_input":{"command":"echo hello","description":"Run echo hello command"}}
```

The differences are not cosmetic: key casing, `timestamp` as epoch-millis versus ISO-8601,
the tool named `bash` versus `Bash`, and `toolArgs` delivered as a **JSON-encoded string**
versus `tool_input` as a **nested object**. This machine's own pre-existing
`~/.copilot/hooks/orca.json` uses the PascalCase dialect, which is presumably why it works
despite contradicting the published reference.

Both dialects accepted the same response body — a bare
`{"permissionDecision":"deny","permissionDecisionReason":"…"}` on stdout with exit 0 — so the
*output* contract appears shared even where the input contract is not.

**This is the single most useful portability fact in the document:** the PascalCase dialect
makes codex, copilot and claude code all speak the same `PreToolUse` payload, so one hook
executable can serve three harnesses with no per-harness adapter.

### `COPILOT_HOME` — the second per-session route

Pointing `COPILOT_HOME` at a throwaway directory containing only `hooks/probe.json` works
identically:

```
COPILOT_HOME=<throwaway> copilot -p "Run the shell command: echo hello. …" \
  --allow-all-tools --log-level none --no-color -s
```

> The command was blocked by a hook. The shell execution was denied before the command could
> run.

with the marker file written. Two things this establishes:

- **Credentials do not live in `COPILOT_HOME`.** The throwaway home contained no auth
  material and the session authenticated anyway (this machine has no `GH_TOKEN`,
  `GITHUB_TOKEN` or `COPILOT_GITHUB_TOKEN` exported). Where they actually live was not
  investigated — a system keyring is the obvious guess but is **not verified**.
- The directory copilot creates for itself when given a fresh home is small and disposable:
  `config.json`, `hooks/`, `installed-plugins/`, `session-state/`, `session-store.db{,-shm,-wal}`.

Between the two routes, `--plugin-dir` is the better fit for a runner: it is additive
(the user's real settings, skills and MCP servers still load) where `COPILOT_HOME` is
wholesale replacement.

### `--additional-mcp-config` — **confirmed live**

```
copilot -p "Call the acid_ping tool from the acidprobe MCP server and report the exact text it returns. Do not use the shell." \
  --allow-all-tools --log-level none --no-color -s \
  --additional-mcp-config '{"mcpServers":{"acidprobe":{"type":"local","tools":["*"],"command":"node","args":[".../mcp-stdio.js"]}}}'
```

Observed:

> The exact text returned by the `acid_ping` tool is:
> ```
> ACID-STDIO-TOKEN-7391
> ```

with `{"_meta":{"progressToken":1},"name":"acid_ping","arguments":{}}` in the server's marker
file. Inline JSON, no `@file` needed, no folder-trust prompt in a `/tmp` working directory,
nothing written to `~/.copilot/mcp-config.json`. Unlike codex, no sandbox or approval knob was
needed — `--allow-all-tools` sufficed.

### The one place copilot does write under the user's config root

`--plugin-dir` is not entirely free of side effects. Before the probes `~/.copilot` had
neither directory; after them it has:

```
drwxr-xr-x installed-plugins        (empty)
drwxr-xr-x plugin-data/_direct/77e2b4666e333694b1dd1d2caca29216de0ea813fa8cab1b5187e1e3b01a3eba
drwxr-xr-x plugin-data/_direct/85496df5836521b865827c3596aeee69e4405974b65dee2dcd417d1b54ab95fa
```

— one 64-hex directory per distinct `--plugin-dir` path, under a `_direct` namespace. Both
were empty. The hash is **not** a plain sha256 of the plugin directory path (checked, along
with seven other obvious pre-images: path with trailing slash, `_direct:`-prefixed, name
concatenations); **derivation not identified.** These are state directories, not config
files — no user setting was altered — but a runner that launches many short-lived sessions
from many temporary plugin directories will accrete empty directories under `~/.copilot`
forever unless it reuses one stable plugin-dir path. **Reusing one path is the right
default**, and it also sidesteps the concurrency question entirely if the hook script reads
its per-session configuration from the environment rather than from the file.

---

## Comparison table

### Per-session hook injection

| | claude code | codex | copilot cli |
| --- | --- | --- | --- |
| Inline on the command line | **yes** — `--settings '<json>'` | **yes** — `-c 'hooks.<Event>=[…]'` | no (7 flag names probed, all rejected) |
| Extra flag required | none | **`--dangerously-bypass-hook-trust`** | none |
| Failure mode if forgotten | n/a | **silent** — hook simply absent | n/a |
| Directory route | `--setting-sources` | `CODEX_HOME` | `--plugin-dir`, `COPILOT_HOME` |
| Writes to user config? | no | no | no (creates empty `plugin-data/_direct/<hash>/`) |
| Outranks the permissive mode? | yes (`bypassPermissions`) | yes (blocked under `-s read-only`) | yes (`--allow-all-tools`) |
| Payload dialect | `hook_event_name`/`tool_name`/`tool_input` | same | **both**, selected by key casing |

### Per-session MCP injection

| | claude code | codex | copilot cli |
| --- | --- | --- | --- |
| Flag | `--mcp-config` | `-c mcp_servers.<name>.…` | `--additional-mcp-config` |
| stdio | yes | **verified** | **verified** |
| streamable HTTP | yes | **verified** | not tested here (`--transport http` documented) |
| Exclusive mode | `--strict-mcp-config` | `exec --ignore-user-config` | **none** — augment only |
| Extra gate on the call | none | **sandbox must be `danger-full-access`** in `exec` | none beyond `--allow-all-tools` |

---

## Design implications

1. **The runner is a launcher.** Nothing in this research requires writing to
   `~/.codex/config.toml`, `~/.codex/hooks.json`, `~/.copilot/settings.json`,
   `~/.copilot/hooks/` or `~/.claude/settings.json`. The file-ownership, crash-cleanup,
   concurrent-session and don't-clobber-the-package-manager problems that #56 was worried
   about **do not arise**. The runner's tool-control facet can be specified as a
   command-line construction problem.
2. **One flag stands between "gated" and "silently ungated" on codex.** Every codex
   invocation that carries `-c hooks.…` must also carry `--dangerously-bypass-hook-trust`,
   and the runner should treat a missing flag as a hard error rather than a default. Because
   that flag also un-gates the *user's* hooks for the invocation, the paired flag
   `exec --ignore-user-config` is the honest companion: it makes the session's hook set
   exactly the set the runner passed. Worth an explicit invariant in the runner's design:
   *codex sessions are launched with the user's config unread.*
3. **Copilot needs one runner-owned directory on disk, and it should be exactly one.** A
   single stable plugin directory (e.g. `~/.local/share/<runner>/copilot-plugin/`) with a
   `plugin.json` and a `hooks.json` whose hook command is a fixed runner binary. Per-session
   variation goes in the environment, not the file — which removes the concurrency problem
   and stops `~/.copilot/plugin-data/_direct/` from growing without bound.
4. **Write the hook binary against the Claude Code payload and nothing else.** claude, codex
   and copilot-in-PascalCase-mode all deliver `{hook_event_name, session_id, cwd, tool_name,
   tool_input}`, and all three accept a deny expressed the same way. The camelCase copilot
   dialect buys nothing and costs a second parser. (Caveat: the PascalCase acceptance is
   undocumented and contradicts the loader visible in the bundle, so it is a compatibility
   shim that could regress — the runner should assert on it at startup rather than assume it.)
5. **The toolbox gets session identity for free on codex.** Every codex `tools/call` carries
   `_meta["x-codex-turn-metadata"]` with `session_id`, `turn_id`, `model`, `sandbox` and
   `reasoning_effort`. A toolbox daemon can attribute calls to sessions without a side
   channel, at least for codex. Copilot's calls carried only `{"_meta":{"progressToken":1}}`
   — **no session identity on the wire**, so copilot attribution needs the environment or a
   per-session server URL.
6. **Codex's MCP-under-sandbox behaviour is a live constraint on the chokepoint design.**
   "The agent's only tools come from the toolbox" plus "the agent runs read-only" is, on
   codex 0.146.0 in `exec` mode, currently unachievable — the MCP calls get cancelled. Either
   the runner accepts `-s danger-full-access` and relies on the toolbox plus hooks for
   containment (which is the architecture anyway), or this needs re-testing on a later
   version. Do not design around `default_tools_approval_mode`; it did not work.

---

## Open questions worth a follow-up ticket

1. **What is the pre-image of codex's `trusted_hash`?** Twenty-two formulae failed. If it
   were known, a runner could inject trust inline and drop
   `--dangerously-bypass-hook-trust` entirely, which would close implication 2's foot-gun.
   Answering it probably means reading `codex-rs/hooks/src/engine/discovery.rs` upstream
   rather than probing the binary.
2. **Does a `-c`-supplied codex hook have a trust key at all?** If it is categorically
   untrustable (no source file to key on), the bypass flag is not a workaround but the only
   design, and that should be stated as such.
3. **Does the inline `-c hooks.…` route work in the interactive `codex` TUI?** Both `-c` and
   `--dangerously-bypass-hook-trust` are on the top-level command, so it should, but only
   `codex exec` was tested. The runner drives a PTY, so this matters.
4. **Is copilot's PascalCase hook dialect deliberate?** It contradicts the bundle's own Zod
   schema and GitHub's reference. If it is an accidental compatibility path it may vanish,
   and implication 4 would need a per-harness adapter after all.
5. **Where do copilot's credentials live**, given a fresh `COPILOT_HOME` authenticated fine?
   This bears on whether `COPILOT_HOME` is a safe isolation primitive for a multi-account
   runner — which #42 says is the runner's problem.
6. **How is `~/.copilot/plugin-data/_direct/<64-hex>/` keyed?** Only matters if the runner
   ends up using more than one plugin directory.

*(Two of #44's open questions are now closed: #3 — codex `-c mcp_servers.*` does register a
server, both transports — and #5 — codex has a per-session hook route after all, copilot has
a per-session directory route, and neither harness makes the runner a config mutator.)*
