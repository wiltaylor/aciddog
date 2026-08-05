# opencode

Research for [#46](https://github.com/wiltaylor/aciddog/issues/46), part of the map [#42](https://github.com/wiltaylor/aciddog/issues/42).

**Question.** What is opencode, and what would supporting it require? opencode is the only harness in the target set (claude code, codex, copilot cli, pi, omp, opencode) with no prior art in this repo, so it is the one most likely to break assumptions the old design carried.

**Sources.** All claims below are from the opencode source tree and its first-party docs, plus live probing of the binary installed on this machine. Repo cloned at commit `66fdd51f0d6db8e47e876721c855ea155043b74c` (branch `dev`, 2026-08-05). Local binary `/usr/bin/opencode`, version `1.18.10`; latest published release `v1.18.13` (2026-08-04). Paths of the form `packages/…` refer to the opencode tree, not this repo. Docs live in the repo itself under `packages/web/src/content/docs/` and are published at `https://opencode.ai/docs/…`.

Where a claim was verified by running the binary it is marked **(probed)**.

---

## 1. What it is, who makes it, how it is installed and invoked

opencode is an open-source (MIT) terminal AI coding agent. GitHub repo `anomalyco/opencode` — the repo was created 2025-04-30 under the `sst` org and `github.com/sst/opencode` still redirects there, so most external references use the old path. It is the work of the SST/Anomaly team; the `LICENSE` reads `Copyright (c) 2025 opencode`, and `sst.config.ts` at the tree root confirms the SST lineage. ~193k stars, releases roughly daily (v1.18.11 on 2026-08-01, v1.18.12 and v1.18.13 on 2026-08-04).

It is **not** a single-purpose CLI. The repo is a 30-package Bun/TypeScript monorepo (`packages/`) shipping, from one codebase: the CLI, a headless HTTP server, a TUI (built on `@opentui`), a **desktop app** (Electron, `.dmg`/`.deb`/`.rpm`/`.AppImage`), a **web UI**, a **Slack integration**, a **GitHub Action**, an **ACP server**, a hosted **console** (`console.opencode.ai`), and its own model gateway products (**opencode Zen**, **opencode Go**).

**Install.** Multiple channels, listed in `README.md`:

- `curl -fsSL https://opencode.ai/install | bash` — downloads a prebuilt single binary into **`$HOME/.opencode/bin`** and edits shell rc files (`install`, line ~68).
- `npm i -g opencode-ai@latest` (or bun/pnpm/yarn).
- `brew install anomalyco/tap/opencode` (their tap, "always up to date") or `brew install opencode` (official formula, lags).
- `scoop`/`choco` on Windows, `pacman -S opencode` on Arch, `paru -S opencode-bin`, `mise use -g opencode`, `nix run nixpkgs#opencode`.
- Release assets are per-platform archives (`opencode-linux-x64.tar.gz`, `opencode-linux-x64-musl.tar.gz`, `-baseline` variants for old CPUs, `opencode-darwin-arm64.zip`, `opencode-windows-x64.zip`).

So the binary can legitimately live at `~/.opencode/bin/opencode`, `/usr/bin/opencode` (distro package — this is what is installed here), a Homebrew prefix, an npm global bin, or a nix store path. **Discovery must be `PATH`-first; there is no one canonical install path.**

**Invocation surfaces** (`packages/web/src/content/docs/cli.mdx`):

| Surface | Command | Shape |
| --- | --- | --- |
| TUI | `opencode [project]` | interactive, also starts an HTTP server on a random port |
| Headless one-shot | `opencode run [message..]` | non-interactive, streams to stdout, exits |
| Headless server | `opencode serve` | HTTP + SSE, OpenAPI 3.1 |
| Server + browser UI | `opencode web` | as above plus a web front-end |
| Editor protocol | `opencode acp` | JSON-RPC nd-JSON over stdio (Agent Client Protocol) |
| Attach a TUI to a server | `opencode attach <url>` | remote TUI |
| CI | `opencode github run` | the GitHub Action path |

Plus management subcommands: `auth` (login/list/logout), `console` (account login/logout/switch/orgs — see §3), `session list|delete`, `export`, `import`, `models`, `mcp add|list|auth|logout|debug`, `agent create|list`, `stats`, `plugin`, `db [query]`, `db path`, `debug`, `upgrade`, `uninstall`, `pr <number>`.

Version detection: `opencode --version` prints a bare semver (`1.18.10`) **(probed)**. The version is a compile-time global (`OPENCODE_VERSION`) baked into the binary; when built from source it reports the literal string `local` (`packages/core/src/installation/version.ts`). The same file exposes an **installation channel** (`latest`, `beta`, `prod`, `local`, …) which, notably, changes the database filename (§2).

---

## 2. Session model

**Sessions are first-class and resumable, with stable ids.** IDs look like `ses_04d77378dffeT03d0QKcWNKnP0` **(probed)**.

Resumption flags exist on `tui`, `run` and `attach` alike: `--continue`/`-c` (last session), `--session <id>`/`-s`, and `--fork` (branch the session rather than append). `opencode session list --format json` returns, across **all projects at once** **(probed)**:

```json
[{ "id": "ses_…", "title": "Ready status check", "updated": 1785406737819,
   "created": 1785406736498, "projectId": "global",
   "directory": "/…/omp_test" }]
```

**Headless invocation is a genuine first-class mode, not a bolted-on flag.** `packages/opencode/src/cli/cmd/run.ts` documents three modes at the top of the file: non-interactive (default), interactive local (`--mini`), and interactive attach. In the default mode it "sends a single prompt, streams events to stdout, and exits when the session goes idle". Piped stdin is read and concatenated onto the message (`process.stdin.isTTY ? undefined : await Bun.stdin.text()`). `--format json` emits **raw JSON events** rather than formatted text. It is the *interactive* mode that requires a TTY (`--mini requires a TTY stdout`), not the headless one. In headless mode the CLI additionally injects a deny ruleset for `question`, `plan_enter` and `plan_exit` so the agent cannot block on a prompt, and `--auto` auto-approves everything not explicitly denied.

**No PTY is needed to drive opencode.** This is the single most consequential fact in this section.

**Where session state lives: one global SQLite database.** `packages/core/src/database/database.ts`:

```
$XDG_DATA_HOME/opencode/opencode.db          (default; WAL mode)
$XDG_DATA_HOME/opencode/opencode-<channel>.db (non-standard install channels)
$OPENCODE_DB                                  (override: absolute path, :memory:, or a name relative to the data dir)
```

Verified: `opencode db path` → `/home/wil/.local/share/opencode/opencode.db` **(probed)**. The data dir also contains `opencode-local.db`, `opencode.db-wal`, `opencode.db-shm`, `auth.json`, `log/`, `repos/`, `bin/`.

Tables (`packages/core/src/session/sql.ts`, `project/sql.ts`): `project`, `project_directory`, `session`, `message`, `part`, `todo`, `session_message`, plus `account`, `account_state`, `credential`, `permission`, `share`, `event`. A `session` row carries `project_id`, `directory`, `parent_id` (subagent sessions are child rows), `title`, `version`, `cost`, `tokens_input/output/reasoning/cache_read/cache_write`, `agent`, `model`, `permission`, `revert`, `share_url`. Projects are keyed by worktree with a `project_directory` join table typed `main | root | git_worktree`.

**There are no per-session JSONL transcript files anywhere.** Reading a transcript means either `opencode export <sessionID>` (JSON to stdout, `--sanitize` to redact), or `opencode db <query>` / opening the SQLite file, or the HTTP API. `opencode import` accepts an export file or a share URL.

**The server multiplexes projects.** One `opencode serve` process serves every project; the target directory is chosen **per request** via a `?directory=` query parameter or the `x-opencode-directory` header, defaulting to the server's cwd (`packages/opencode/src/server/routes/instance/httpapi/middleware/workspace-routing.ts:87`). Verified: `GET /project/current?directory=/home/wil/dev` **(probed)**.

---

## 3. Authentication

There are **two independent** auth systems, which is itself a trap.

### 3a. Provider credentials — `auth.json`

`packages/opencode/src/auth/index.ts`:

- File: **`$XDG_DATA_HOME/opencode/auth.json`** (i.e. `~/.local/share/opencode/auth.json`), written mode `0600`.
- Shape: a **flat JSON object keyed by provider id**, one entry per provider. Verified **(probed)**:
  ```json
  { "github-copilot": { "type": "oauth", "access": "…", "refresh": "…", "expires": 1785… },
    "zai-coding-plan": { "type": "api", "key": "…" } }
  ```
- Three credential variants: `oauth` (`refresh`, `access`, `expires`, optional `accountId`, optional `enterpriseUrl`), `api` (`key`, optional `metadata` map), and `wellknown` (`key` + `token` — see §4).

**Providers.** opencode routes through the [AI SDK](https://ai-sdk.dev) and the [models.dev](https://models.dev) registry: "75+ LLM providers" plus local models. `packages/web/src/content/docs/providers.mdx` documents ~45 by name — Anthropic, OpenAI, Amazon Bedrock, Azure OpenAI, Google Vertex, GitHub Copilot, GitLab Duo, Groq, Cerebras, DeepSeek, Fireworks, OpenRouter, Ollama (local and cloud), LM Studio, llama.cpp, xAI, Z.AI, Snowflake Cortex, SAP AI Core, Vercel AI Gateway, Cloudflare AI Gateway, and their own **opencode Zen** and **opencode Go** gateways. Anything OpenAI-compatible can be added as a **custom provider** with an arbitrary id.

**OAuth vs API key.** Both. OAuth device/browser flows are supplied by *plugins* implementing an `auth` hook (`packages/opencode/src/provider/auth.ts`); the built-ins are GitHub Copilot, OpenAI/Codex, Azure, Cloudflare, DigitalOcean, Modal, Snowflake Cortex and xAI (`packages/opencode/src/plugin/index.ts`). Login is `opencode auth login` (or `/connect` in the TUI), and there is an HTTP path too: `POST /provider/{id}/oauth/authorize` → `POST /provider/{id}/oauth/callback`, plus `PUT /auth/:id` to write a credential directly.

**Refresh writes back through the server.** The Codex/ChatGPT plugin refreshes on expiry and calls `input.client.auth.set({…})` (`packages/opencode/src/plugin/openai/codex.ts:366`), which lands in the same shared `auth.json`.

**Anthropic subscriptions are explicitly not supported.** `providers.mdx` states that plugins allowing Claude Pro/Max use "were bundled with previous versions of opencode but that is no longer the case as of 1.3.0", because "Anthropic explicitly prohibits this". ChatGPT Plus, GitHub Copilot and GitLab Duo subscriptions *are* supported with zero setup. For aciddog this means opencode cannot consume a Claude subscription the way claude code, pi and omp do — an Anthropic API key is the only supported route.

### 3b. opencode Console accounts — SQLite, and only one at a time

Separately from providers there is an account system for `console.opencode.ai` (SSO / orgs / enterprise). Commands: `opencode console login|logout [email]|switch|orgs|open` (`packages/opencode/src/cli/cmd/account.ts`; the subcommands are hidden from `--help`, `describe: false`, and are **undocumented on the docs site**).

Storage is the SQLite DB, not a file: `account` rows (`id`, `email`, `url`, `access_token`, `refresh_token`, `token_expiry`) plus a **singleton** `account_state` row hard-coded to `id = 1` holding `active_account_id` and `active_org_id` (`packages/core/src/account/sql.ts`, `packages/opencode/src/account/repo.ts`). Multiple console accounts can be *stored*; exactly one can be *active*, process-wide and machine-wide.

### 3c. Are multiple accounts on one provider expressible?

**Not in the credential store — no.** `auth.json` is a map keyed by provider id; a second Copilot account overwrites the first. The `oauth` variant carries an optional `accountId` field but it is metadata, not part of the key. The console `account_state` singleton is worse: one active account, globally.

Three workarounds exist, all imperfect:

1. **`OPENCODE_AUTH_CONTENT`** — an **undocumented** env var read in `Auth.all()` (`packages/opencode/src/auth/index.ts:59`) whose JSON value replaces the whole credential map for that process. Verified: `OPENCODE_AUTH_CONTENT='{"zai-coding-plan":{…}}' opencode auth list` shows exactly one credential **(probed)**. This is the cleanest per-process multi-account lever. Caveat: it is **read-only** — `Auth.set`/`Auth.remove` still write the real `auth.json`, so a token refresh under an injected identity writes to the wrong place. It appears in neither the docs nor `packages/core/src/flag/flag.ts`, so it is unsupported surface that could vanish in any of the ~daily releases.
2. **`XDG_DATA_HOME`** — relocating it moves `auth.json`, the DB and everything else. Verified: `XDG_DATA_HOME=/tmp/x opencode db path` → `/tmp/x/opencode/opencode.db` **(probed)**. But it is a *generic* env var that leaks into every subprocess the agent spawns — exactly the objection `aciddog-subman` already records against copilot (`aciddog-subman/src/provider.rs:85`).
3. **Duplicate provider entries** — declare `myprovider-a` / `myprovider-b` in config with separate `options.apiKey`, each keyed independently in `auth.json`. Works for API keys, not for OAuth.

**`OPENCODE_CONFIG_DIR` does not help.** Verified: with it set, `opencode auth list` still reads `~/.local/share/opencode/auth.json` **(probed)**. Config and credentials are on different roots and only the config root is relocatable by a dedicated env var.

---

## 4. Configuration

**Format:** JSON or JSONC (`opencode.json` / `opencode.jsonc`), schema at `https://opencode.ai/config.json`. Supports `{env:VAR}` and `{file:path}` substitution.

**Eight tiers, merged not replaced**, in ascending precedence (`packages/web/src/content/docs/config.mdx`):

1. **Remote** — `<url>/.well-known/opencode`, fetched over HTTP at config load for every `wellknown`-type credential in `auth.json` (`packages/opencode/src/config/config.ts:360`). The response may itself point at a second `remote_config.url` which is also fetched.
2. **Global** — `~/.config/opencode/opencode.json` (XDG config).
3. **`$OPENCODE_CONFIG`** — arbitrary path.
4. **Project** — `opencode.json` in the project; discovery walks up from cwd to the nearest git directory.
5. **`.opencode/` directories** — agents, commands, plugins, skills, tools, themes. Plural names are canonical; singular is a back-compat alias.
6. **`$OPENCODE_CONFIG_CONTENT`** — inline JSON.
7. **Managed files** — `/etc/opencode/` (Linux), `/Library/Application Support/opencode/` (macOS), `%ProgramData%\opencode` (Windows). Root-owned, not user-overridable.
8. **macOS managed preferences** — the `ai.opencode.managed` MDM preference domain, read from `/Library/Managed Preferences/…plist`. Highest priority, cannot be overridden at all.

**Other roots:**

- `~/.config/opencode/tui.json` (or `$OPENCODE_TUI_CONFIG`) — a **separate** TUI config with its own schema (`https://opencode.ai/tui.json`) holding theme, keybinds, scroll and notification settings. `theme`/`keybinds`/`tui` keys in `opencode.json` are deprecated and auto-migrated.
- `$XDG_DATA_HOME/opencode/` — `auth.json`, `opencode.db`, `log/`, `repos/`, `bin/`.
- `$XDG_CACHE_HOME/opencode/` — `bin/`, npm plugin `node_modules/`.
- `$XDG_STATE_HOME/opencode/` — lock files.
- `$HOME/.opencode/bin/` — the binary, when installed by the curl script.

There are ~50 `OPENCODE_*` environment variables including ~17 `OPENCODE_EXPERIMENTAL_*` feature flags (`cli.mdx`, `packages/core/src/flag/flag.ts`).

**It reads other harnesses' config.** By default opencode loads `~/.claude/CLAUDE.md` and project `CLAUDE.md` as instruction files (`packages/opencode/src/session/instruction.ts:62,66`), and discovers skills from `.claude/skills/`, `~/.claude/skills/`, `.agents/skills/` and `~/.agents/skills/` in addition to its own `.opencode/skills/`. Verified live: the agent list returned by a running server contains `external_directory` allow-rules for every skill under `/home/wil/.claude/skills/…` on this machine **(probed)**. Three env vars turn this off: `OPENCODE_DISABLE_CLAUDE_CODE`, `..._PROMPT`, `..._SKILLS`. Its own instruction files are `AGENTS.md` (global: `~/.config/opencode/AGENTS.md`) and the deprecated `CONTEXT.md`.

---

## 5. Tool model

**Built-in tools** (verified live via `GET /experimental/tool/ids` **(probed)**): `bash`, `read`, `edit`, `write`, `apply_patch`, `glob`, `grep`, `task`, `webfetch`, `websearch`, `todowrite`, `skill`, `question`, `invalid`. Plus `lsp` behind `OPENCODE_EXPERIMENTAL_LSP_TOOL`. `grep`/`glob` shell out to ripgrep.

**MCP: yes, both transports.** Configured under `mcp` in `opencode.json` as `type: "local"` (with `command: [...]` and `environment`) or `type: "remote"` (with `url`), each with an `enabled` toggle. Servers can also be added at runtime via `POST /mcp`, managed with `opencode mcp add|list|debug`, and **MCP servers with OAuth are supported** (`opencode mcp auth|logout`). Status is readable at `GET /mcp` **(probed: `{}` with none configured)**.

**Tool restriction is a real, granular permission system** — the strongest of the six harnesses. `packages/web/src/content/docs/permissions.mdx`:

- Every rule resolves to `allow` | `ask` | `deny`.
- Keys are tool names plus two synthetic guards: **`external_directory`** (fires when any tool touches a path outside the project worktree) and **`doom_loop`** (fires when the same tool call repeats three times with identical input).
- Rules can be objects keyed by glob-ish patterns matched against tool *input*: `"bash": {"*": "ask", "git *": "allow", "rm *": "deny"}`, `"edit": {"*": "deny", "docs/*.mdx": "allow"}`. Last matching rule wins. `~`/`$HOME` expand.
- Defaults are **permissive**: most permissions default to `allow`; only `doom_loop` and `external_directory` default to `ask`; `read` allows everything except `*.env` files.
- Overridable per agent, and `permission` can be pinned by MDM.
- The legacy boolean `tools: {write: false}` config is deprecated as of v1.1.1 and folded into `permission`.
- `$OPENCODE_PERMISSION` accepts an inline JSON ruleset — a per-process restriction lever that needs no config file.

**Caveat from their own `SECURITY.md`:** "opencode does **not** sandbox the agent. The permission system exists as a UX feature… it is not designed to provide security isolation."

**Agents.** Two kinds: `primary` (Build, Plan) and `subagent` (General, Explore, Scout), plus hidden system agents (compaction, title, summary). Defined either in `opencode.json` under `agent`, or as markdown-with-YAML-frontmatter in `~/.config/opencode/agents/` or `.opencode/agents/` — the same shape claude code uses. `opencode agent create --path --description --mode --permissions` runs non-interactively. `subagent_depth` caps nesting (default 1).

**Extensibility.** Custom tools are TS/JS files in `.opencode/tools/`. Slash commands are markdown in `.opencode/commands/` or objects under `command` in config. **Hooks are JavaScript/TypeScript plugins**, not shell hooks: files in `.opencode/plugins/` and `~/.config/opencode/plugins/`, or npm packages listed under `plugin` in config (auto-installed with Bun into `~/.cache/opencode/node_modules/`). Hook names look like `tool.execute.before`/`after`. `--pure` disables external plugins; `OPENCODE_DISABLE_DEFAULT_PLUGINS` disables built-ins.

**Policies** (`experimental.policies`) allow/deny at a coarser grain — currently only `provider.use`, e.g. deny using OpenAI at all.

---

## 6. Lifecycle observability

This is opencode's standout capability and the mirror image of every other harness in the set. An external process can learn **a great deal** about a running session, but only by speaking HTTP — not by tailing files.

**HTTP + SSE** (`packages/web/src/content/docs/server.mdx`, verified live **(probed)**):

- `GET /global/health` → `{"healthy":true,"version":"1.18.10"}` — health *and* version in one call.
- `GET /doc` → OpenAPI 3.1 spec, from which clients are generated.
- `GET /event` → SSE stream; first frame is `{"type":"server.connected"}`, then the bus.
- `GET /session`, `GET /session/:id`, `GET /session/:id/message`, `/children`, `/todo`, `/diff`.
- `GET /session/status` → `{ [sessionID]: {type: "idle"} | {type: "busy"} | {type: "retry", attempt, message, next} }`.
- Control: `POST /session/:id/abort`, `/fork`, `/revert`, `/summarize`, `/share`, `POST /session/:id/permissions/:permissionID` to answer a permission request programmatically.
- Drive it: `POST /session/:id/message` (blocking), `POST /session/:id/prompt_async` (fire and forget), `/command`, `/shell`.
- Introspect: `GET /agent`, `GET /config`, `PATCH /config`, `GET /provider`, `GET /mcp`, `GET /lsp`, `GET /formatter`, `GET /experimental/tool/ids`, `GET /vcs`, `GET /project`.
- Drive the TUI remotely: `POST /tui/append-prompt`, `/submit-prompt`, `/execute-command`, `/show-toast`.

**Event vocabulary** (from the generated SDK types, `packages/sdk/js/src/gen/types.gen.ts`): `server.connected`, `server.instance.disposed`, `session.created`, `session.updated`, `session.deleted`, `session.idle`, `session.status`, `session.error`, `session.compacted`, `session.diff`, `message.updated`, `message.removed`, `message.part.updated`, `message.part.removed`, `permission.updated`, `permission.replied`, `todo.updated`, `file.edited`, `file.watcher.updated`, `lsp.updated`, `lsp.client.diagnostics`, `command.executed`, `vcs.branch.updated`, `pty.created`/`updated`/`exited`/`deleted`, `installation.update-available`, `installation.updated`, `tui.*`.

**Other channels:** `opencode run --format json` streams the same events to stdout for a one-shot; `opencode stats` reports token usage and cost by day/tool/model/project; `opencode export` dumps a whole session; logs go to `$XDG_DATA_HOME/opencode/log` or stderr with `--print-logs --log-level DEBUG`; `POST /log` lets external tools write into that log; mDNS advertisement (`--mdns`) makes servers discoverable on the LAN; SQLite is directly queryable via `opencode db "<sql>" --format json|tsv`.

**Auth on the server is one shared HTTP basic password** (`OPENCODE_SERVER_PASSWORD`, username defaults to `opencode`), plus a CORS origin allowlist. There is no per-client token, no scoping — anyone who can reach the port and knows the password can run arbitrary bash in any project on that machine.

---

## 7. Where opencode breaks the common-harness shape

This is the deliverable. The shared harness-identity library is scoped on the premise that a harness is *a binary to discover, a version to detect, a canonical config path and a canonical credential path*. Judged against the shape the other five actually have in this repo today — `aciddog-run/src/runner/creds.rs:682`, `aciddog-run/src/runner/chatlog.rs:258`, `aciddog-run/src/runner/trust.rs:138`, `aciddog-subman/src/provider.rs:87` — that premise holds for opencode only in the weakest sense, and four of the load-bearing assumptions underneath it fail outright.

### 7.1 It is not a home-dotfile harness. Config and credentials are on different roots.

The other five are uniformly `$HOME/.<name>/…`: `~/.claude`, `~/.codex`, `~/.copilot`, `~/.pi/agent`, `~/.omp/agent`, each holding *both* config and credentials, each relocatable (for claude and codex) with a single env var that moves the whole thing.

opencode is **XDG, and split across three roots**:

| What | Where | Relocatable by |
| --- | --- | --- |
| config | `$XDG_CONFIG_HOME/opencode/` | `OPENCODE_CONFIG_DIR`, `OPENCODE_CONFIG` |
| TUI config | `$XDG_CONFIG_HOME/opencode/tui.json` | `OPENCODE_TUI_CONFIG` |
| **credentials** | `$XDG_DATA_HOME/opencode/auth.json` | **only `XDG_DATA_HOME`** |
| **sessions** | `$XDG_DATA_HOME/opencode/opencode.db` | `OPENCODE_DB` |
| binary (curl install) | `$HOME/.opencode/bin/` | n/a |

**A `config_rel` + `env_var` pair — the shape of `aciddog-subman`'s `IsolationSpec` — cannot express opencode.** It needs at minimum a config root and a *separate* data root, and moving the data root means clobbering the generic `XDG_DATA_HOME`, which leaks into every subprocess. That is precisely the objection already recorded against copilot. opencode is a *second* member of the "cannot be isolated cleanly" class, and unlike copilot it is one you would actually want to isolate, because it is the harness with the richest multi-provider credential store.

If the shared library models "canonical config path" as one path, it is wrong for opencode. Model it as a **set of named roots** (`config`, `data`, `cache`, `state`, `bin`) and it survives — that also describes the other five (whose roots simply happen to coincide).

### 7.2 There is no credential *file per account*, and no place to put one.

`auth.json` is a flat map keyed by provider id. One Copilot login, one Anthropic key, one Z.AI key — full stop. The console account table can hold several rows but pins exactly one active via a singleton `account_state` row with a hard-coded `id = 1`.

The map has no room for a second account on the same provider. There is no `--profile`, no `--account`, no `OPENCODE_ACCOUNT`. The only per-process lever is `OPENCODE_AUTH_CONTENT`, which is **undocumented, absent from the `Flag` module, and read-only** — refresh writes still go to the real `auth.json`. In a repo where "credentials live in the runner" and "the runner must watch for OAuth token refreshes and fan them out to all live harness instances", opencode is the harness where that fan-out has nowhere to land: two concurrent opencode processes on different Copilot accounts will race each other writing the same file, and the loser silently gets the wrong token.

**Blunt version: multi-account on opencode is not supported by opencode. Any support aciddog offers is aciddog swapping files or injecting an undocumented env var out from under it.**

### 7.3 Session state is a SQLite database, not JSONL files. `aciddog-run`'s transcript ingest has nothing to read.

`aciddog-run/src/runner/chatlog.rs` tails per-session JSONL under `~/.claude/projects`, `~/.codex/sessions`, `~/.copilot/session-state`, `~/.pi/agent/sessions`, `~/.omp/agent/sessions`, matching files by session id embedded in the filename. Its whole design — `collect_jsonl`, `stem_names_session`, "the file is named for it" — assumes append-only text files on disk.

opencode has **no such files**. Everything is rows in one WAL-mode SQLite DB whose *filename varies by installation channel*. Reading a transcript means `opencode export`, `opencode db "<sql>"`, opening the DB with a SQLite client (with all the WAL/locking care that implies for a file another process is actively writing), or subscribing to `GET /event`. None of these is "tail a file".

The right answer is almost certainly the SSE bus — it is *better* than JSONL tailing, giving structured `message.part.updated`, `session.idle`, `permission.updated` and `todo.updated` events with no parsing guesswork. But it is a different mechanism entirely, and the runner's chatlog module cannot be extended to cover it; it has to grow a second backend.

### 7.4 The interaction model is a client/server API, not a PTY.

Every other harness is driven the way a human drives it: spawn it on a PTY, feed keystrokes, scrape the screen. `aciddog-run` is built around `portable-pty` (the one dependency the old workspace could not even hoist).

opencode inverts this. The TUI *is* a client of an HTTP server that the same binary starts. `opencode serve` gives you that server with no terminal at all. `opencode run` is genuinely headless — piped stdin, `--format json` event stream, exits on idle, no TTY required. `opencode acp` speaks JSON-RPC over stdio. There is a typed JS SDK, a Go SDK, and an OpenAPI 3.1 spec at `/doc` you could generate a Rust client from. `opencode attach` connects a TUI to a server someone else started, and opencode itself hosts PTYs behind `/pty` for the *user*, inverting the usual relationship.

Driving opencode through a PTY would be strictly worse than the API in every dimension. So the runner needs a second spawn/observe strategy — and the orchestrator's "attach mode and a simple web UI showing terminal UI" has, for opencode alone, a first-class answer already built (`opencode web`, `opencode attach`, mDNS discovery).

### 7.5 Consequences that are milder than they look

Recording these so they are not mistaken for blockers:

- **Binary discovery** is normal, just multi-path. `PATH` lookup works; nine install channels mean no canonical location, but `~/.opencode/bin` is worth a fallback probe.
- **Version detection** is normal and slightly *better* than the others: `opencode --version` prints a bare semver, and a running server reports `{healthy, version}` on `/global/health`. Two wrinkles: source builds report the string `local` rather than a semver, and releases land roughly daily — pinning behaviour to a version range will age badly.
- **Hooks are JS/TS plugins, not shell hooks.** This is *not* a new break: `aciddog-pkg/src/pkg/capability.rs` already marks omp's hooks `Unsupported` for exactly this reason. opencode joins omp in that cell.
- **Skills, subagents, commands, MCP, settings all map cleanly** onto the existing capability matrix — SKILL.md with frontmatter, markdown agents with frontmatter, markdown commands, `mcp` config block. In fact opencode *already reads* `~/.claude/skills` and `CLAUDE.md`, so a package manager deploying claude-format skills gets opencode support nearly free.
- **Trust dialogs**: `aciddog-run/src/runner/trust.rs` pre-accepts per-project trust for claude and codex. opencode has no trust dialog — permissions default to `allow`. One fewer thing to pre-seed.

### 7.6 Two things opencode has that no other harness does

Worth flagging because they push *outward* on scope rather than breaking it:

- **Remote and MDM-managed config.** Config tiers 1, 7 and 8 come from an HTTP endpoint (`.well-known/opencode`, fetched at every config load for every `wellknown` credential), from root-owned directories (`/etc/opencode/`), and from macOS MDM preference domains. **The effective config is not derivable from local user files.** A package manager that computes "what settings does this harness have" by reading files will be wrong on any enterprise-managed machine, and the top two tiers are deliberately not user-overridable. `opencode debug config` is the only honest way to ask.
- **Permission expressiveness.** `bash` rules matched against parsed commands, `edit` rules matched against path globs, plus `external_directory` and `doom_loop` guards, all overridable per agent and injectable per process via `$OPENCODE_PERMISSION`. The toolbox goal — "this agent can only reach the sandbox", enforced not merely configured — has more native purchase here than anywhere else in the set, though their own `SECURITY.md` is emphatic that it is UX, not isolation.

### 7.7 Verdict on the shared harness-identity library

The library's scope is **half right**. Binary discovery and version detection are fine and genuinely common. "Canonical config and credential paths" is the part that is wrong, in two ways at once:

1. **One path per harness is the wrong arity.** opencode needs a set of named roots (config, data, cache, state, bin) that do not share a parent. Modelling roots as a set costs nothing for the other five, whose roots coincide.
2. **Paths alone are the wrong abstraction for credentials.** For the other five, "the credential path" is a complete answer. For opencode the credential store is a provider-keyed map with an active-account singleton in a database, an undocumented env-var override, and refresh-write-back through a running server. Any consumer that treats "credential path" as "the file to copy" will produce a design that silently corrupts state on opencode.

Recommendation: keep the library to **discovery + version + a named-root map**, and let credentials stay entirely in the runner as already decided — but state explicitly in the runner's design doc that opencode's credential model is *provider-keyed, single-account, server-mediated*, and that multi-account support for it is either out of scope or built on the undocumented `OPENCODE_AUTH_CONTENT` with eyes open.

---

## Sources

Primary, all consulted directly:

- **Repository** — `github.com/anomalyco/opencode` (`github.com/sst/opencode` redirects here), cloned at `66fdd51f0d6db8e47e876721c855ea155043b74c`, branch `dev`, 2026-08-05. MIT.
- **Source files** — `packages/core/src/global.ts`, `packages/core/src/flag/flag.ts`, `packages/core/src/database/database.ts`, `packages/core/src/database/path.ts`, `packages/core/src/session/sql.ts`, `packages/core/src/project/sql.ts`, `packages/core/src/account/sql.ts`, `packages/core/src/credential/sql.ts`, `packages/core/src/installation/version.ts`, `packages/opencode/src/auth/index.ts`, `packages/opencode/src/account/repo.ts`, `packages/opencode/src/provider/auth.ts`, `packages/opencode/src/plugin/index.ts`, `packages/opencode/src/plugin/openai/codex.ts`, `packages/opencode/src/config/config.ts`, `packages/opencode/src/session/instruction.ts`, `packages/opencode/src/cli/cmd/run.ts`, `packages/opencode/src/cli/cmd/run/runtime.stdin.ts`, `packages/opencode/src/cli/cmd/account.ts`, `packages/opencode/src/server/routes/instance/httpapi/middleware/workspace-routing.ts`, `packages/sdk/js/src/gen/types.gen.ts`, `install`, `README.md`, `SECURITY.md`, `package.json`.
- **First-party docs** (in-repo under `packages/web/src/content/docs/`, published at `https://opencode.ai/docs/`) — `cli.mdx`, `config.mdx`, `server.mdx`, `sdk.mdx`, `providers.mdx`, `permissions.mdx`, `tools.mdx`, `mcp-servers.mdx`, `agents.mdx`, `skills.mdx`, `plugins.mdx`, `acp.mdx`, `enterprise.mdx`, `go.mdx`.
- **GitHub API** — `repos/anomalyco/opencode` and its releases, for ownership, stars, cadence and release-asset names.
- **Live probing** — `opencode` 1.18.10 installed at `/usr/bin/opencode` on the research machine: `--version`, `db path`, `auth list`, `session list --format json`, `serve --port 41234` plus `curl` against `/global/health`, `/agent`, `/session/status`, `/project/current`, `/event`, `/mcp`, `/experimental/tool/ids`; and env-var checks of `XDG_DATA_HOME`, `OPENCODE_CONFIG_DIR`, `OPENCODE_AUTH_CONTENT`.

This repo, for the shape being compared against: `aciddog-pkg/src/pkg/capability.rs`, `aciddog-subman/src/provider.rs`, `aciddog-run/src/runner/creds.rs`, `aciddog-run/src/runner/chatlog.rs`, `aciddog-run/src/runner/trust.rs`.

No blog posts or secondary summaries were used.
