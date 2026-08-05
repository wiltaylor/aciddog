# Harness config and settings: where the files live, what shape they have

Research for [#45](https://github.com/wiltaylor/aciddog/issues/45), a child of the map
[#42](https://github.com/wiltaylor/aciddog/issues/42). Feeds the package manager's two-tier
settings design — a *generic* tier translated into each harness's native format, plus an
*agent-specific* passthrough tier — and the shared harness library's canonical-paths surface.

Researched **2026-08-05** against primary sources: official documentation, published JSON
schemas, upstream source code, and (where a harness ships its own reference) the installed
binary's own help output. Versions pinned at time of research:

| harness | binary | version researched | upstream |
|---|---|---|---|
| claude code | `claude` | docs + `json.schemastore.org` schema, Aug 2026 | <https://code.claude.com/docs/en/settings> |
| codex | `codex` | `openai/codex` `main`, Aug 2026 | <https://github.com/openai/codex> |
| copilot cli | `copilot` | **1.0.78** (npm `@github/copilot`) | <https://github.com/github/copilot-cli> |
| pi | `pi` | 0.83.0 (`@earendil-works/pi-coding-agent`) | <https://github.com/earendil-works/pi> |
| omp | `omp` | 17.2.9 (`@oh-my-pi/pi-coding-agent`) | <https://github.com/can1357/oh-my-pi> |
| opencode | `opencode` | `sst/opencode` `dev`, Aug 2026 | <https://opencode.ai/docs/config/> |

Claims that could not be tied to a primary source are marked **UNCONFIRMED** and must not be
built on. Section [10](#10-prior-art-disagreements) lists every place the archived
`aciddog-pkg` / `aciddog-subman` code disagrees with upstream.

> **Volatility warning.** Copilot CLI ships near-daily and its published docs lag its binary;
> codex moved its reference docs off GitHub entirely and its in-repo `docs/config.md` is now a
> stub. Treat the *shipped artifact* (`copilot help config`, `codex-rs/core/config.schema.json`)
> as the authority, not a rendered docs page. The package manager should therefore key off
> file paths and top-level container keys — which are stable — rather than long key lists.

---

## 1. The one-page answer

**All six harnesses now have both user scope and project scope.** That is a change from what
the archive assumed: codex and copilot both grew project-scope config during 2026.

| | user settings file | project settings file | format |
|---|---|---|---|
| **claude code** | `~/.claude/settings.json` | `.claude/settings.json` + `.claude/settings.local.json` | JSON |
| **codex** | `~/.codex/config.toml` | `.codex/config.toml` (trust-gated, key denylist) | TOML |
| **copilot cli** | `~/.copilot/settings.json` | `.github/copilot/settings.json` + `.local.json` (14-key allowlist) | JSON/JSONC |
| **pi** | `~/.pi/agent/settings.json` | `.pi/settings.json` (trust-gated) | JSON |
| **omp** | `~/.omp/agent/config.yml` | `.omp/config.yml` (cwd only, no ancestor walk) | YAML |
| **opencode** | `~/.config/opencode/opencode.json` | `opencode.json[c]` (walks up to worktree root) | JSONC |

**Credentials are separate from settings in five of six** — the exception is copilot, whose
plaintext-fallback token lands inside its auto-managed `config.json`.

**No harness stores its settings anywhere XDG-canonical except opencode.** Five put a dot-dir
directly in `$HOME` on every platform, including macOS and Windows.

---

## 2. Per-harness reference

### 2.1 Claude Code

**Paths.**

| scope | path | notes |
|---|---|---|
| managed (Linux) | `/etc/claude-code/managed-settings.json` | plus `managed-settings.d/` fragments |
| managed (macOS) | `/Library/Application Support/ClaudeCode/managed-settings.json` | |
| managed (Windows) | `C:\Program Files\ClaudeCode\managed-settings.json` | also plist / HKLM / HKCU delivery |
| server-managed | cached at `~/.claude/remote-settings.json` | Teams/Enterprise |
| user | `~/.claude/settings.json` | Windows: `%USERPROFILE%\.claude\settings.json` |
| project | `.claude/settings.json` | committed |
| project-local | `.claude/settings.local.json` | gitignored when Claude Code saves |

`CLAUDE_CONFIG_DIR` relocates the whole `~/.claude` tree.
Sources: <https://code.claude.com/docs/en/settings>, <https://code.claude.com/docs/en/installation>.

**Not settings: `~/.claude.json`.** Despite the name it is *state*, not configuration — OAuth
session, per-project trust and tool approvals, caches, and **user- and local-scope MCP
servers**. The docs are explicit that `~/.claude/settings.json` is the settings mechanism and
`~/.claude.json` holds "your OAuth session, MCP server configurations for user and local
scopes, per-project state … and various caches"
(<https://code.claude.com/docs/en/settings>). Verified on-disk: `~/.claude.json` on this
machine has top-level keys `numStartups`, `installMethod`, `projects`, `oauthAccount`,
`machineID`, … and no settings keys.

**Schema.** JSON, flat top-level object, optional
`"$schema": "https://json.schemastore.org/claude-code-settings.json"`. That schema is the
machine-readable authority and currently declares **142 top-level properties**. The ones the
package manager cares about:

| key | shape |
|---|---|
| `model` | string — alias (`"opus"`) or full model ID |
| `env` | `Record<string,string>` — applied to every session *and* subprocesses |
| `permissions` | `{allow[], deny[], ask[], defaultMode, additionalDirectories[], disableBypassPermissionsMode, disableAutoMode}` |
| `hooks` | `Record<EventName, HookMatcher[]>` — 31 event names incl. `PreToolUse`, `PostToolUse`, `SessionStart`, `SessionEnd`, `Stop`, `UserPromptSubmit`, `Notification`, `PermissionRequest`, `SubagentStart`, `SubagentStop`, `PreCompact`, `FileChanged`, `WorktreeCreate` |
| `sandbox` | `{enabled, network, filesystem, excludedCommands[], bwrapPath, …}` |
| `statusLine`, `outputStyle`, `enabledPlugins`, `apiKeyHelper`, `cleanupPeriodDays`, `includeCoAuthoredBy`, `availableModels`, `fallbackModel`, `effortLevel`, `autoUpdatesChannel`, `claudeMdExcludes` | assorted |
| managed-only | `claudeMd`, `policyHelper`, `forceLoginMethod`, `forceLoginOrgUUID`, `allowManagedPermissionRulesOnly`, `allowedMcpServers`, `deniedMcpServers`, `allowManagedHooksOnly`, … |

`permissions.defaultMode` enum: `acceptEdits | bypassPermissions | default | delegate |
dontAsk | plan | auto | manual`. Permission rules are `ToolName(pattern)` strings, e.g.
`Bash(npm run test *)`, `Read(./.env)`, `mcp__server__tool`.
Source: <https://json.schemastore.org/claude-code-settings.json>, <https://code.claude.com/docs/en/settings>.

**MCP.** Three scopes, and **none of them is `settings.json`**:

| scope | file | shared |
|---|---|---|
| local (default) | `~/.claude.json`, nested under the project's path entry | no |
| project | `.mcp.json` at repo root | yes, via git |
| user | `~/.claude.json`, top-level `mcpServers` | no |

Precedence local > project > user > plugin > claude.ai connector; "the entire server entry
from that source is used; fields are not merged across scopes." Transports `http` (alias
`streamable-http`), `sse` (deprecated), `stdio`, `ws`. Entry fields: `type`, `command`, `args`,
`env`, `url`, `headers`, `headersHelper`, `timeout`, `oauth{clientId, scopes,
authServerMetadataUrl, callbackPort}`. Project servers need interactive approval unless
`enableAllProjectMcpServers` / `enabledMcpjsonServers` is set — and as of v2.1.196 that
approval is ignored in an untrusted folder.
Source: <https://code.claude.com/docs/en/mcp>.

**Instructions.** `CLAUDE.md` chain, **concatenated broadest-first**, not overriding: managed
`/etc/claude-code/CLAUDE.md` → `~/.claude/CLAUDE.md` → `./CLAUDE.md` or `./.claude/CLAUDE.md`
→ `./CLAUDE.local.md` → lazily-loaded subdirectory `CLAUDE.md`. `@path` imports, max 4 levels
deep, expanded at startup. `--system-prompt` / `--append-system-prompt` at the CLI.
Source: <https://code.claude.com/docs/en/memory>.

**Components.** `.claude/skills/<name>/SKILL.md`, `.claude/agents/*.md`, `.claude/commands/*.md`
(and `~/.claude/…` for user scope), all markdown + YAML frontmatter.

**Credentials.** `~/.claude/.credentials.json` mode 0600 on Linux and Windows; **macOS
Keychain** instead of a file. Honours `CLAUDE_CONFIG_DIR`. Auth precedence: cloud-provider
creds → `ANTHROPIC_AUTH_TOKEN` → `ANTHROPIC_API_KEY` → `apiKeyHelper` → `CLAUDE_CODE_OAUTH_TOKEN`
→ subscription OAuth. Source: <https://code.claude.com/docs/en/authentication>.

**Merge.** Precedence, highest first: managed → CLI args → `.claude/settings.local.json` →
`.claude/settings.json` → `~/.claude/settings.json`. Per-key override, **except that
permission rules merge across scopes rather than override** — the docs call this out
explicitly. `env` objects do *not* per-key merge across scopes.

---

### 2.2 Codex (OpenAI)

**Paths.** Nine config layers, documented in `codex-rs/config/src/loader/mod.rs` and
`loader/README.md`. **Precedence highest-first**:

| layer | path |
|---|---|
| CLI `-c`/`--config` | dotted-path TOML writes |
| project | `<dir>/.codex/config.toml` for each ancestor up to the project root; closest to cwd wins |
| profile | `${CODEX_HOME}/<name>.config.toml` when `--profile <name>` is used |
| user | `${CODEX_HOME}/config.toml`, default `~/.codex/config.toml` |
| enterprise cloud | managed bundle fragments |
| system | `/etc/codex/config.toml` · `%ProgramData%\OpenAI\Codex\config.toml` |
| admin | macOS managed preferences (MDM) |

`CODEX_HOME` overrides the home dir but **must already exist as a directory or codex hard-errors**.
No XDG, no `%APPDATA%` — `~/.codex` on every platform.
There is a parallel admin stack at `/etc/codex/requirements.toml`.
Source: <https://github.com/openai/codex/blob/main/codex-rs/config/src/loader/mod.rs>,
<https://github.com/openai/codex/blob/main/codex-rs/config/src/loader/README.md>.

**Project config exists — and is fenced.** `.codex/config.toml` is real and first-class, but:

- it is **only loaded in a trusted directory** (untrusted dirs still get user + system config);
- `PROJECT_LOCAL_CONFIG_DENYLIST` hard-blocks these keys from project scope, with the source
  comment *"Project-local config comes from repository contents, so it should not get to choose
  where a user's credentials are sent or which local commands are run"*:
  `openai_base_url`, `chatgpt_base_url`, `apps_mcp_product_sku`, `model_provider`,
  `model_providers`, `notify`, `profile`, `profiles`,
  `experimental_realtime_webrtc_call_base_url`, `experimental_realtime_ws_base_url`, `otel`;
- a malformed project file aborts startup when the dir is trusted.

Note that **`[projects."/path"] trust_level` lives in the *user* `config.toml`, never the
project's own file** — a repo cannot declare itself trusted.

**Schema.** TOML, `#[schemars(deny_unknown_fields)]`. The machine-readable authority is
[`codex-rs/core/config.schema.json`](https://github.com/openai/codex/blob/main/codex-rs/core/config.schema.json).
Package-manager-relevant keys:

| key | shape |
|---|---|
| `model`, `model_provider`, `model_context_window`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity` | scalars; effort enum `minimal\|low\|medium\|high\|xhigh` |
| `instructions`, `developer_instructions`, `model_instructions_file` | string / string / absolute path |
| `project_doc_max_bytes` (default 32768), `project_doc_fallback_filenames`, `project_root_markers` (default `[".git"]`) | AGENTS.md loading controls |
| `approval_policy` | `untrusted \| on-request` (default) `\| granular \| never`; **`on-failure` is now just a serde alias for `on-request`** |
| `sandbox_mode` | `read-only \| workspace-write \| danger-full-access` |
| `[sandbox_workspace_write]` | `writable_roots[]`, `network_access`, `exclude_tmpdir_env_var`, `exclude_slash_tmp` |
| `default_permissions` + `[permissions.<name>]` | newer replacement: `extends`, per-path `read`/`write`/`deny`, `[permissions.<n>.network.domains]` globs. **Cannot coexist with `sandbox_mode`/`sandbox_workspace_write` in the same layer.** |
| `[shell_environment_policy]` | `inherit` (`all\|core\|none`), `ignore_default_excludes`, `exclude[]`, `include_only[]`, `set{}`, `filters{}`; **mixing `filters` with the legacy `exclude`/`include_only` is a hard deserialization error** |
| `[mcp_servers.<name>]` | see below |
| `[projects."<abs path>"]` | `trust_level = "trusted" \| "untrusted"` |
| `profile`, `[profiles.<name>]` | profile selection; profiles are a **restricted subset** of top-level keys |
| `[features]`, `[hooks]`, `[skills]`, `[agents]`, `[plugins]`, `[memories]`, `[tui]`, `[otel]`, `[windows]` | newer sub-tables |
| `notify` | `Vec<String>` argv of an external notifier |

**Removed since the archive was written:** `disable_response_storage`, `model_max_output_tokens`,
`experimental_instructions_file` (replaced by `model_instructions_file`), `experimental_resume`.
Zero occurrences in the current schema.

**MCP.** `[mcp_servers.<name>]` **inside `config.toml`** — codex is the only harness that puts
MCP in the same file as its settings. Transport is an untagged enum inferred from which key you
set: stdio = `command` (+ `args`, `env`, `env_vars`, `cwd`); streamable-HTTP = `url` (+
`bearer_token_env_var`, `http_headers`, `env_http_headers`, `oauth.client_id`, `oauth_resource`,
`scopes`, `auth`). Common: `enabled`, `required`, `startup_timeout_sec`, `tool_timeout_sec`,
`enabled_tools`, `disabled_tools`, `default_tools_approval_mode`, `environment_id`.
**A literal `bearer_token` is deliberately rejected** — only `bearer_token_env_var` is accepted.
CLI: `codex mcp add|get|list|remove|login|logout`, which writes into `~/.codex/config.toml`.
Source: <https://github.com/openai/codex/blob/main/codex-rs/config/src/mcp_types.rs>.

**Instructions.** User: `${CODEX_HOME}/AGENTS.override.md` else `${CODEX_HOME}/AGENTS.md` —
**first non-empty wins, only one is used**. Project: for every directory from project root down
to cwd, the first hit among `AGENTS.override.md`, `AGENTS.md`, then each
`project_doc_fallback_filenames` entry — at most one file per directory. Joined with the literal
separator `"\n\n--- project-doc ---\n\n"`. Shared byte budget `project_doc_max_bytes` (32 KiB
default) consumed root-first; `0` disables AGENTS.md entirely. A repo cannot change
`project_root_markers` for its own AGENTS.md scan — project layers are deliberately skipped in
that resolution.
Source: <https://github.com/openai/codex/blob/main/codex-rs/core/src/agents_md.rs>.

**Hooks.** `~/.codex/hooks.json` and `<repo>/.codex/hooks.json`, gated by `[features] hooks = true`,
with per-hook `trusted_hash` entries recorded under `[hooks.state]` in `config.toml`. Verified
on-disk: this machine's `~/.codex/config.toml` carries `[features] hooks = true` and
`[hooks.state."…/hooks.json:pre_tool_use:0:0"] trusted_hash = "sha256:…"`, and `~/.codex/hooks.json`
uses `{"hooks": {"<Event>": [{"hooks": [{"type": "command", "command": "…", "timeout": 10}]}]}}`.
Note the extra nesting level relative to Claude Code's shape.

**Credentials.** `${CODEX_HOME}/auth.json`. Both the ChatGPT OAuth material **and** the API key
live in the same file, discriminated by `auth_mode`; the API-key JSON member is literally
uppercase `OPENAI_API_KEY`. Storage backend is selectable via top-level
`cli_auth_credentials_store`: `file` (default) / `keyring` / `auto` / `ephemeral`. MCP OAuth
credentials are stored **separately** at `${CODEX_HOME}/.credentials.json` or the keyring, per
`mcp_oauth_credentials_store`.
Source: <https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/storage.rs>.

**Merge.** Genuine **recursive TOML deep merge** across layers (`merge_toml_values`), with
per-key origin tracking. Note the counter-intuitive ordering: **project beats profile**.

---

### 2.3 Copilot CLI

This is `@github/copilot` (binary `copilot`), **not** the older `gh copilot` gh-extension.

**Paths.**

| scope | path |
|---|---|
| user settings | `~/.copilot/settings.json` |
| user auto-managed state | `~/.copilot/config.json` (JSONC; header literally reads `// User settings belong in settings.json. // This file is managed automatically.`) |
| user MCP | `~/.copilot/mcp-config.json` |
| user LSP | `~/.copilot/lsp-config.json` |
| user hooks | `~/.copilot/hooks/*.json` |
| user agents / skills / instructions | `~/.copilot/agents/*.agent.md`, `~/.copilot/skills/`, `~/.copilot/copilot-instructions.md`, `~/.copilot/instructions/**/*.instructions.md` |
| repo settings | `.github/copilot/settings.json` |
| repo settings (personal) | `.github/copilot/settings.local.json` |
| repo MCP | `.mcp.json`, else `.github/mcp.json` |
| repo hooks | `.github/hooks/*.json` |
| repo agents | `.github/agents/*.agent.md` |
| managed | `/etc/github-copilot/managed-settings.json` (Linux); `/Library/Application Support/GitHubCopilot/` (macOS); `%ProgramFiles%\GitHubCopilot\` (Windows) |

`COPILOT_HOME` overrides the config dir itself (not its parent); default `$HOME/.copilot` on
every platform. **`XDG_CONFIG_HOME` is not an override** — the only XDG code path is a one-time
*migration* that moves files out of `$XDG_CONFIG_HOME/.copilot` into `~/.copilot`.
There is no `COPILOT_CONFIG_DIR`.
Sources: <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference>,
`copilot help config`, `copilot help environment`.

Independently verified in the shipped bundle
(`~/.copilot/pkg/universal/1.0.40/app.js`): the literals
`join(".github","copilot","settings.json")`, `join(".github","copilot","settings.local.json")`,
`join(".claude","settings.json")` and `join(".claude","settings.local.json")` are all present.

**Copilot CLI reads Claude Code's repo settings.** A five-key `claudeRepo` allowlist is read
from `.claude/settings.json` / `.claude/settings.local.json`: `companyAnnouncements`,
`disableAllHooks`, `enabledPlugins`, `extraKnownMarketplaces`, `hooks`. This is undocumented
and is a real hazard for a package manager: **writing `hooks` into `.claude/settings.json` also
installs them into Copilot CLI.**

**Schema.** Plain JSON (JSONC accepted); `$schema` is accepted and ignored. 84 top-level user
keys. Package-manager-relevant ones:

| key | shape |
|---|---|
| `model` | string, e.g. `"claude-sonnet-5"`, `"gpt-5.6-sol"`, `"auto"` |
| `effortLevel`, `contextTier`, `planModel`, `planEffortLevel`, `planContextTier` | reasoning / context tier |
| `subagents.{agents,disabledSubagents,maxConcurrency,maxDepth}` | per-subagent model/effort/tier |
| `hooks` | inline hook definitions, same schema as `.github/hooks/*.json` |
| `disableAllHooks`, `disabledHooks` | |
| `allowedUrls[]`, `deniedUrls[]` | URL allow/deny — **the only persistable permission surface at user scope** |
| `permissions.{allow,ask,deny}` | present in the schema but flagged *enterprise-managed*; **not enforced from `~/.copilot/settings.json`** (see below) |
| `sandbox.*` | `enabled`, `userPolicy.filesystem.{readwritePaths,readonlyPaths,deniedPaths}`, `userPolicy.network.*` — managed-scope only |
| `statusLine.{type,command,padding,refreshInterval}` | |
| `disabledMcpServers`, `enabledMcpServers`, `disabledSkills`, `skillDirectories` | |
| `enabledPlugins`, `extraKnownMarketplaces`, `strictKnownMarketplaces` | |
| `theme` (`default\|github\|dim\|high-contrast\|colorblind`), `banner` (`always\|once\|never`), `renderMarkdown`, `screenReader`, `respectGitignore`, `includeCoAuthoredBy`, `autoUpdate`, `logLevel`, `experimental` | |

Naming is camelCase, with five accepted legacy snake_case aliases (`include_coauthor`,
`reasoning_effort`, `sub_agents`, `update_channel`, `color_mode`).

`trustedFolders` is documented by `copilot help config` but is **not** a `settings.json` key —
it lives in the auto-managed `~/.copilot/config.json`. Settings still sitting in `config.json`
are migrated into `settings.json` on startup.

**Tool permissions are effectively CLI-only.** The grammar (`copilot help permissions`) is
`kind(argument)`: `shell(git push)`, `shell(git:*)` (wildcard applies to the command stem, so it
matches `git push` but not `gitea`), `write(.env)` (relative matches trailing path components in
*any* directory), `<mcp-server>(<tool>)`, `url(https://*.github.com)`. Deny always beats allow,
including `--allow-all-tools`. Flags: `--allow-tool`, `--deny-tool`, `--available-tools`,
`--excluded-tools` (visibility, orthogonal to approval), `--allow-all-paths`, `--add-dir`,
`--allow-url`/`--deny-url`, `--allow-all` ≡ `--yolo`.
A live A/B test found `permissions.deny: ["shell(echo)"]` in `~/.copilot/settings.json` was
**silently ignored** while the identical `--deny-tool 'shell(echo)'` blocked the call.

**MCP.** From `copilot mcp --help`, verbatim: user `~/.copilot/mcp-config.json`; workspace
`.mcp.json` **or** `.github/mcp.json`; plus plugin-provided servers. The two workspace files are
**first-match-wins, not merged**. Top-level key `mcpServers` (VS Code's `servers` is *not*
interchangeable). Fields: `type` (`local` | `stdio` | `http` | `sse`; the CLI writes `local`),
`command`, `args`, `env`, `url`, `headers`, `tools` (`["*"]` or explicit), `timeout`.
Workspace MCP requires folder trust.

**Instructions — additive, not overriding.** Assembly order:
`~/.copilot/copilot-instructions.md` → `.github/copilot-instructions.md` → `AGENTS.md` →
`CLAUDE.md` → `GEMINI.md` → `~/.copilot/instructions/**/*.instructions.md` →
`.github/instructions/**/*.instructions.md`. Extra roots via
`COPILOT_CUSTOM_INSTRUCTIONS_DIRS`; disable with `--no-custom-instructions`.

**Skills.** `copilot skill --help`, verbatim: project `.github/skills/`, `.agents/skills/`, or
`.claude/skills/`; personal `~/.copilot/skills/` or `~/.agents/skills/`; plugin-bundled; plus
custom dirs. **This is the same `.agents/skills` convention pi and omp use.**

**Custom slash commands do not exist.** No `.prompt.md`, no `.github/prompts/`, no
`~/.copilot/prompts/`. Skills and custom agents are the substitutes.

**Credentials.** OS keychain by default. On keychain failure the CLI offers a plaintext
fallback into `~/.copilot/config.json` under `copilotTokens` (gated by the `storeTokenPlaintext`
setting). Env override precedence `COPILOT_GITHUB_TOKEN` → `GH_TOKEN` → `GITHUB_TOKEN`. It does
**not** reuse `gh` CLI credential files (no `hosts.yml`, no `apps.json`).

**Merge.** Rank `{user: 0, repo: 1, local: 2}`, with managed on top; per-key override.
Non-user scopes are **restricted allowlists**:

- `repo` (14 keys): `companyAnnouncements`, `disableAllHooks`, `enabledPlugins`,
  `extraKnownMarketplaces`, `hooks`, `mergeStrategy`, `includeCoAuthoredBy`, `respectGitignore`,
  `deniedUrls`, `disabledMcpServers`, `disabledSkills`, `model`, `effortLevel`, `contextTier`.
- `claudeRepo` (5 keys, from `.claude/settings.json`): as listed above.
- `managed` (12 keys): `allowedMcpServers`, `deniedMcpServers`, `enabledPlugins`,
  `extraKnownMarketplaces`, `forceRemoteSettingsRefresh`, `model`, `permissions`, `remoteControl`,
  `sandbox`, `shellShortcut`, `strictKnownMarketplaces`, `telemetry`.

Deny-lists use union merge — "repository can add entries, never remove". Repo config is gated on
folder trust: in an untrusted folder `.github/copilot/settings.json`, `.mcp.json`,
`.github/hooks` and `.claude/settings.json` are never opened.

---

### 2.4 pi

npm `@earendil-works/pi-coding-agent`, repo <https://github.com/earendil-works/pi> (the CLI is
`packages/coding-agent`; `earendil-works/pi-mono` redirects there).

**Paths.** `~/.pi/agent/` for user scope — note the **`agent` subdirectory** — and `.pi/` in the
project root. Env override is **`PI_CODING_AGENT_DIR`**; there is no `PI_HOME` or
`PI_CONFIG_DIR`. Resolution is literally `homedir() + "/.pi/agent"` on every platform: no XDG,
no `%APPDATA%`, no `~/Library/Application Support`.

```
~/.pi/agent/
├── settings.json   auth.json   models.json   trust.json
├── skills/  extensions/  prompts/  themes/  sessions/  bin/  npm/  git/
└── AGENTS.md   SYSTEM.md   APPEND_SYSTEM.md
```

Other env vars: `PI_CODING_AGENT_SESSION_DIR`, `PI_PACKAGE_DIR`, `PI_OFFLINE`,
`PI_SKIP_VERSION_CHECK`, `PI_TELEMETRY`, `PI_EXPERIMENTAL`.

**Schema.** Flat JSON, no `$schema`, no version key. Groups (from
`packages/coding-agent/docs/settings.md`): model/thinking (`defaultProvider`, `defaultModel`,
`defaultThinkingLevel` `off|minimal|low|medium|high|xhigh|max`, `thinkingBudgets{}`), UI
(`theme`, `externalEditor`, `defaultProjectTrust` **global-only**, `uiMode`, …), network
(`httpProxy` **global-only**), `compaction{}`, `retry{}`, `branchSummary{}`, delivery
(`steeringMode`, `followUpMode`, `transport`), terminal/images, shell (`shellPath`,
`shellCommandPrefix`, `npmCommand`), `sessionDir`, `enabledModels[]`, and the **resource
arrays** `packages[]`, `extensions[]`, `skills[]`, `prompts[]`, `themes[]` +
`enableSkillCommands`. Resource arrays support globs plus `!pattern` exclude, `+path`
force-include, `-path` force-exclude; relative paths resolve against `~/.pi/agent` or `.pi`.

**Custom providers/models** live in a separate `~/.pi/agent/models.json`, single top-level key
`providers`, each with `baseUrl`, `api` (`openai-completions` | `openai-responses` |
`anthropic-messages` | `google-generative-ai`), `apiKey`, `models[]`.

**MCP: none.** The README states flatly *"**No MCP.** Build CLI tools with READMEs (see Skills),
or build an extension that adds MCP support."* There is no `mcpServers` key anywhere.

**Hooks: no shell hooks.** The equivalent is the TypeScript extension event bus
(`pi.on("tool_call")` can return `{block: true, reason}`). Extensions auto-load from
`~/.pi/agent/extensions/*.ts` (or `*/index.ts`) and `.pi/extensions/…` (trust-gated),
transpiled via `jiti`.

**Subagents: none natively** — the README says spawn pi instances via tmux or build your own
with extensions; an official `examples/extensions/subagent/` exists.

**Commands** = *prompt templates*: `~/.pi/agent/prompts/*.md` and `.pi/prompts/*.md`
(trust-gated), filename becomes `/name`, frontmatter `description` + `argument-hint`, args
`$1`, `$@`, `$ARGUMENTS`, `${1:-default}`.

**Skills — `.agents/skills` confirmed.** Load roots: `~/.pi/agent/skills/`, **`~/.agents/skills/`**,
`.pi/skills/`, and **`.agents/skills/`** in cwd and every ancestor up to the git repo root
(trust-gated). In the `.pi`/`~/.pi/agent` roots, loose root `.md` files count as skills; in the
`.agents` roots they are ignored. Frontmatter `name` + `description` required, plus `license`,
`compatibility`, `metadata`, `allowed-tools`, `disable-model-invocation`. The docs explicitly
suggest `{"skills": ["~/.claude/skills", "~/.codex/skills"]}` to reuse other harnesses' skills.

**Instructions.** Context files: per directory, first match among `AGENTS.md`, `AGENTS.MD`,
`CLAUDE.md`, `CLAUDE.MD`. Order is `~/.pi/agent/AGENTS.md` first, then every ancestor from
filesystem root down to cwd; all concatenated; loaded regardless of trust; `--no-context-files`
disables. System prompt replacement is separate: `.pi/SYSTEM.md` (trusted) else
`~/.pi/agent/SYSTEM.md`; append via `APPEND_SYSTEM.md`. **There is no `PI.md`.**

**Tool permissions: none in config.** `docs/security.md`: *"Pi does not include a built-in
sandbox… This is intentional."* Gating is CLI-only — `--tools`, `--exclude-tools`,
`--no-builtin-tools`, `--no-tools` — plus experimental skill-frontmatter `allowed-tools`.
Project **trust** (`~/.pi/agent/trust.json`, nearest-ancestor decision, global
`defaultProjectTrust` = `ask|always|never`) is an input-loading guard, not a sandbox.

**Credentials.** `~/.pi/agent/auth.json`, mode 0600, flat map of provider key → entry:
`{type: "api_key", key}` or `{type: "oauth", refresh, access, expires, accountId?}`. `key`
values support `"!cmd"` (shell out, e.g. `!op read 'op://…'`) and `"$VAR"` interpolation.
Resolution: CLI `--api-key` → `auth.json` → environment variable. **No SQLite anywhere.**

**Merge.** `.pi/settings.json` overrides `~/.pi/agent/settings.json` with **nested objects
deep-merged**, but only after the project is trusted. `defaultProjectTrust` and `httpProxy` are
global-only. `SYSTEM.md`/`APPEND_SYSTEM.md` are first-match-wins (project replaces global).
Context files concatenate. Skills/extensions/prompts/themes are additive across scopes; on name
collision pi warns and keeps the first found.

---

### 2.5 omp (oh-my-pi)

npm `@oh-my-pi/pi-coding-agent`, binary `omp`, repo <https://github.com/can1357/oh-my-pi>,
homepage <https://omp.sh>. A hard fork of pi — **treat it as a different harness that shares
ancestry, not a reskin**: upstream pi is at 0.83.0, omp at 17.2.9 with its own release train,
its own `@oh-my-pi/*` package graph and vendored Rust crates. `docs/porting-from-pi-mono.md`
maintains an explicit "do not port these upstream patterns" list.

**Paths.** User `~/.omp/agent/config.yml` (`config.yaml` accepted); project `<cwd>/.omp/config.yml`
— and **project settings do not walk ancestors**, only the process cwd's `.omp/` is read.
`~/.omp` on every platform including Windows (`packages/utils/src/dirs.ts` has no win32 branch);
XDG relocation is opt-in via `omp config init-xdg`. Env: `PI_CODING_AGENT_DIR` (relocates the
whole agent dir including `agent.db`), `PI_CONFIG_DIR` (renames `.omp`), `OMP_PROFILE`/`PI_PROFILE`,
`PI_CONFIG_FILES`, `--config <file>` (repeatable). **There is no `OMP_HOME`.**

**Schema.** YAML (`.json`/`.jsonc` also accepted; a legacy `~/.omp/agent/settings.json` is
migrated to `config.yml` on first launch). `omp config list --json` reports **449 keys** across
~120 top-level groups, including: `advisor ask astEdit astGrep auth autolearn bash
bashInterceptor browser collab commands commit compaction disabledProviders display edit
enabledModels extensions gc github grep hindsight lsp marketplace mcp memories memory model
modelRoles modelRoleStorage modelTags providers read retry secrets security skills statusLine
steeringMode task theme thinkingBudgets tier todo tools web_search workspace worktree`.

**Model selection is role-keyed, not a single key.** `modelRoles` maps role → selector; built-in
roles are `default, smol, slow, vision, plan, designer, commit, tiny, task, advisor`. Selectors
look like `anthropic/claude-sonnet-4-5` with an optional `:high` thinking suffix. Custom
providers live in a **separate `~/.omp/agent/models.yml`** under a top-level `providers:` key.

**MCP lives in its own file, not `config.yml`.** Key `mcpServers`, in (in order) project
`.omp/mcp.json` → `.omp/.mcp.json` → user `~/.omp/agent/mcp.json` → `~/.omp/agent/.mcp.json`,
plus root `mcp.json`/`.mcp.json` fallbacks. Top-level keys `$schema`, `mcpServers`,
`disabledServers`, `enabledServers`. Transports `stdio` (default: `command`, `args`, `env`,
`cwd`), `http`, `sse` (`url`, `headers`); shared `enabled`, `timeout`, `auth`, `oauth`.
Schema: <https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/coding-agent/src/config/mcp-schema.json>.
omp additionally *imports* MCP configs from Claude Code, Codex TOML, Gemini, opencode, Cursor,
Windsurf and VS Code.

**Instructions.** Native `~/.omp/agent/AGENTS.md` and `<nearest ancestor>/.omp/AGENTS.md`, plus
`RULES.md` at the same two locations (an always-apply sticky rule, re-attached near the current
turn). Foreign providers are priority-ranked: `native` 100 > `claude` (`.claude/CLAUDE.md`) 80 >
`agents`/`codex` 70 > `gemini` 60 > `opencode` 55 > `github` (`.github/copilot-instructions.md`)
30 > standalone `AGENTS.md` 10. `@path` imports expand inline, 5 hops. `SYSTEM.md` /
`APPEND_SYSTEM.md` / `TITLE_SYSTEM.md` are searched project-first across `.omp`, `.claude`,
`.codex`, `.gemini` with no ancestor walk.

**Subagents.** `~/.omp/agent/agents/*.md` and `<project>/.omp/agents/*.md` **only**.
`.agents/agents/*.md` is *not* a task-agent path, and `.claude/agents`, `.codex/agents`,
`.gemini/agents` are deliberately skipped because their frontmatter is not omp's contract.
Frontmatter: required `name`, `description`; optional `tools`, `spawns`, `model` (prioritized
list, supports `@role` aliases), `thinking-level`, `output` (a JSON schema — subagents return
typed objects), `blocking`, `autoloadSkills`, `read-summarize`, `prewalk`.

**Skills.** Layout `<root>/skills/<name>/SKILL.md`, non-recursive. Native roots
`<ancestor>/.omp/skills/` and `~/.omp/agent/skills/`; **`.agents/skills/` is real but is one of
seven roots** (`omp-plugins` 90, `claude` 80, `claude-plugins`/`codex` 70, `agents` 70,
`opencode` 55, `github` `.github/skills/` 30, `omp-managed` 5), toggled by
`skills.enableAgentsUser` / `skills.enableAgentsProject`.

**Commands.** `.omp/commands/*.md` (project) and `~/.omp/agent/commands/*.md` (user).
`.agent[s]/commands/*.md` is also read, at lower priority. Claude's `.claude/commands/**` is read
recursively with `foo:bar` namespace aliases.

**Hooks: no shell hooks — say it loudly.** There is no `hooks` key in the 449-key schema. What
omp calls a hook is a **TypeScript/JavaScript module** at `.omp/hooks/pre/*` or `.omp/hooks/post/*`
default-exporting `function(pi: HookAPI)`; the loader gates on `.ts`/`.js` only, so a `.sh`
dropped there is discovered but cannot load. `--hook` is now an alias for `--extension`.

**Tool permissions.** Three tiers (`read`/`write`/`exec`) × `tools.approvalMode` =
`always-ask` | `write` | `yolo` — **default `yolo`**. Per-tool overrides in `tools.approval`
(`allow`/`deny`/`prompt`). Ordered `bash.patterns` rules with asymmetric matching: deny/prompt
fire on any segment of a compound command, allow must match the whole line and never applies to
compound lines. Critical patterns (`rm -rf /`, fork bombs, curl-pipe-sh) force a prompt via
`override: true` — but a bare critical override is **ignored in yolo**. There is **no OS-level
sandbox**; isolation is `workspace.additionalDirectories` plus `task.isolation.mode` (subagent
worktrees via APFS clones / btrfs-zfs reflink / overlayfs / projfs).

**Credentials: SQLite.** `~/.omp/agent/agent.db`, table
`auth_credentials(id, provider, credential_type, data, disabled_cause, identity_key, created_at,
updated_at)` — schema dumped live from an installed omp. Sibling tables `auth_credential_blocks`,
`auth_schema_version`, `cache`, `usage_history`, `settings`. `docs/porting-from-pi-mono.md` §15
states the divergence: upstream pi = `proper-lockfile` + `auth.json`, one credential per
provider; omp = *"Credentials stored exclusively in `agent.db`"*, multi-credential with
round-robin and session affinity. **There is no `omp login` or `omp auth` subcommand** —
credential entry is the in-session `/login [provider]` slash command. MCP OAuth credentials are
keyed `mcp_oauth:profile:<profile>:<url>` in the same store.

**Merge.** `defaults ← global ← project ← PI_CONFIG_FILES overlays ← --config overlays ←
runtime overrides`. Objects deep-merge; **scalars and arrays are replaced wholesale** — a project
`disabledProviders` *replaces* the global list rather than extending it, which the docs call the
most common surprise. `omp config set` and `/settings` always write the **global** file; the only
supported project write is a model-role assignment under `modelRoleStorage: project`. Named
profiles (`--profile`, `OMP_PROFILE`) relocate the entire user base to
`~/.omp/profiles/<name>/agent/` and never see the default profile's config.

---

### 2.6 opencode

**Paths.**

| scope | path |
|---|---|
| global | `~/.config/opencode/opencode.json`, `opencode.jsonc` |
| global legacy | `~/.config/opencode/config.json` (still read, loaded *first* = lowest precedence) and `~/.config/opencode/config` (TOML, auto-migrated then deleted) |
| project | `opencode.json` / `opencode.jsonc`, walked **up from cwd to the git worktree root**, reversed so the file nearest cwd wins |
| project dirs | any ancestor `.opencode/opencode.json[c]`, plus `~/.opencode/` |
| system-managed | `/etc/opencode` (Linux) · `/Library/Application Support/opencode` (macOS) · `%ProgramData%\opencode` (Windows) |
| macOS MDM | managed plist domain `ai.opencode.managed` — overrides everything |
| TUI-only | `~/.config/opencode/tui.json`, project `tui.json` |

It uses the `xdg-basedir` package, so **macOS is also `~/.config/opencode`**, not
`~/Library/Application Support`. Env: `OPENCODE_CONFIG` (extra file),
`OPENCODE_CONFIG_DIR` (replaces the global config *directory*), `OPENCODE_CONFIG_CONTENT`
(inline JSON), `OPENCODE_DISABLE_PROJECT_CONFIG`, `OPENCODE_TUI_CONFIG`.
Sources: <https://opencode.ai/docs/config/>, <https://opencode.ai/config.json>.

**Schema.** JSONC (`allowComments` + `allowTrailingCommas` in the published schema). Top-level
keys: `$schema`, `shell`, `logLevel`, `server`, `command`, `skills{paths[],urls[]}`,
`references`, `watcher`, `snapshot`, `plugin`, `share`, `autoupdate`, `disabled_providers`,
`enabled_providers`, `model`, `small_model`, `default_agent`, `subagent_depth`, `username`,
`agent`, `provider`, `mcp`, `formatter`, `lsp`, `instructions`, `permission`, `tools`
(deprecated), `attachment`, `enterprise`, `tool_output`, `compaction`, `experimental`, plus
deprecated `mode` and `layout`.

**`theme`, `keybinds` and `layout` are no longer top-level `opencode.json` keys** — they moved to
`tui.json`, and `normalizeLoadedConfig()` actively *deletes* `theme`/`keybinds`/`tui` from a
loaded `opencode.json`. There is no `attribution` key.

**Model.** `model: "provider/model-id"` (e.g. `"anthropic/claude-sonnet-4-5"`), plus
`small_model`, per-agent `agent.<n>.model`/`.variant`, per-command `command.<n>.model`.
Model tuning lives under `provider.<id>.models.<id>.options` / `.variants`.

**MCP.** The `mcp` object, per server one of three shapes:

- local: `{type: "local", command: string[], cwd?, environment?, enabled?, timeout?}` —
  note **`command` is a single array**, not `command` + `args`;
- remote: `{type: "remote", url, headers?, enabled?, timeout?, oauth?}` where `oauth` is `false`
  or `{clientId, clientSecret, scope, callbackPort, redirectUri}`;
- `{enabled: false}` alone, to disable a server declared elsewhere.

`additionalProperties: false` on both, so unknown keys are a hard error.

**Instructions.** Global chain, first existing wins then break: `~/.config/opencode/AGENTS.md`
→ **`~/.claude/CLAUDE.md`**. Project chain, first *name* that matches anywhere up the tree wins
(all matches for that name across ancestors are included): `AGENTS.md` → `CLAUDE.md` →
`CONTEXT.md` (deprecated). Disable the Claude fallbacks with `OPENCODE_DISABLE_CLAUDE_CODE=1`
(and `…_PROMPT`, `…_SKILLS` variants). `instructions: string[]` takes relative globs, absolute
paths, `~/` paths and `http(s)://` URLs.

**Permissions.** `permission` is either a bare `"ask"|"allow"|"deny"` or an object whose values
are an action string *or* a `Record<pattern, action>` map. Keys: `read`, `edit`, `glob`, `grep`,
`list`, `bash`, `task`, `external_directory`, `lsp`, `skill` (pattern-capable) and `todowrite`,
`question`, `webfetch`, `websearch`, `doom_loop` (action-only); `additionalProperties` is a rule,
so MCP tool names and `*` are accepted. Patterns use `*`/`?` with `~`/`$HOME` expansion, and
**last matching pattern wins**. Per-agent `agent.<n>.permission` merges over the global block.
`OPENCODE_PERMISSION` (a JSON blob) merges over `permission`; `--auto` auto-approves anything
not explicitly denied.

**Agents / commands.** Markdown agents at `{agent,agents}/**/*.md` in each config directory
(`~/.config/opencode/agents/`, `~/.opencode/agents/`, ancestor `.opencode/agents/`); body becomes
`prompt`, frontmatter supplies AgentConfig (`model`, `variant`, `temperature`, `top_p`, `tools`,
`disable`, `description`, `mode` = `subagent|primary|all`, `hidden`, `color`, `steps`,
`permission`). Commands at `{command,commands}/**/*.md`, frontmatter `description`, `agent`,
`model`, `variant`, `subtask`, body = `template`; placeholders `$ARGUMENTS`, `$1`, `` !`cmd` ``,
`@file`. Canonical dir names are now **plural**, singular kept for back-compat.

**Substitution, not environment.** `{env:VAR}` (unset → empty string, never an error) and
`{file:path}` (relative resolves against the *config file's* directory). **There is no
`env`/`environment` top-level key** — env maps exist only at `mcp.<n>.environment`,
`formatter.<n>.environment`, `lsp.<n>.env`, and `provider.<id>.env` (an array of env var *names*
for auto-detection).

**Credentials.** `~/.local/share/opencode/auth.json`, mode 0600 — **the data dir, not the config
dir**. Flat object keyed by provider ID, values tagged: `{type:"api", key, metadata}`,
`{type:"oauth", refresh, access, expires, accountId, enterpriseUrl}`, or
`{type:"wellknown", key, token}`. `OPENCODE_AUTH_CONTENT` supplies the whole blob in place of the
file.

**Merge.** Everything is merged with remeda's `mergeDeep` — recursive object merge, **arrays
replaced wholesale**, with exactly two exceptions: `instructions` is concatenated and
de-duplicated, and `plugin` is accumulated separately via `deduplicatePluginOrigins`. Load order,
later overriding earlier: remote well-known → global (`config.json` → `opencode.json` →
`opencode.jsonc`) → `OPENCODE_CONFIG` → project files (reversed, nearest-cwd wins) → each config
directory's contributions → `OPENCODE_CONFIG_CONTENT` → org remote config → system-managed dir →
macOS managed plist.

---

## 3. Cross-harness settings mapping

This is the raw material for the generic tier. **Read the "no equivalent" rows as hard
constraints on what a generic setting can promise.**

### 3.1 Model selection

| harness | key | file | value shape |
|---|---|---|---|
| claude code | `model` | settings.json | alias (`"opus"`) or full model ID |
| codex | `model` + `model_provider` | config.toml | id + provider key into `model_providers` |
| copilot cli | `model` | settings.json | GitHub-catalog id (`"claude-sonnet-5"`, `"auto"`) |
| pi | `defaultModel` + `defaultProvider` | settings.json | provider + id, or `provider/id` on the CLI |
| **omp** | **`modelRoles.<role>`** | config.yml | `provider/id[:thinking]`, **per role** |
| opencode | `model` (+ `small_model`) | opencode.json | `"provider/model-id"` |

**Translation friction.** omp has *no single "the model" setting* — it has ten built-in roles
(`default, smol, slow, vision, plan, designer, commit, tiny, task, advisor`). A generic
`model = X` can only be written to `modelRoles.default`, which silently leaves the other nine
alone. Conversely, copilot and claude accept only vendor-managed catalog IDs, so a generic model
value is not portable across harnesses at all — the generic tier should express *intent*
("the strongest model", "the cheap model") and let each adapter map it, or accept that model
selection is an agent-specific setting in practice.

### 3.2 Reasoning / thinking effort

| harness | key |
|---|---|
| claude code | `effortLevel` (`low\|medium\|high\|xhigh`), `alwaysThinkingEnabled` |
| codex | `model_reasoning_effort` (`minimal\|low\|medium\|high\|xhigh`), `model_reasoning_summary` |
| copilot cli | `effortLevel`, plus `planEffortLevel`; also `contextTier` |
| pi | `defaultThinkingLevel` (`off\|minimal\|low\|medium\|high\|xhigh\|max`), `thinkingBudgets{}` |
| omp | `:high` suffix on the model selector, `thinkingBudgets` |
| **opencode** | **no equivalent** — no top-level effort key; expressed per-model under `provider.<id>.models.<id>.options`/`variants` |

### 3.3 System prompt and instructions

| harness | discovered files | settings key that adds a file |
|---|---|---|
| claude code | managed → `~/.claude/CLAUDE.md` → `./CLAUDE.md` → `./CLAUDE.local.md` → subdir, concatenated, `@` imports | **none** (`claudeMd` is managed-only; `claudeMdExcludes` only removes) |
| codex | `${CODEX_HOME}/AGENTS.override.md\|AGENTS.md`, then one file per dir root→cwd | `instructions`, `developer_instructions`, `model_instructions_file`, `project_doc_fallback_filenames` |
| copilot cli | `~/.copilot/copilot-instructions.md`, `.github/copilot-instructions.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `*.instructions.md` — all additive | **none** (env `COPILOT_CUSTOM_INSTRUCTIONS_DIRS` only) |
| pi | `AGENTS.md`\|`CLAUDE.md` per dir, root→cwd; `SYSTEM.md`/`APPEND_SYSTEM.md` replace/append | resource arrays only |
| omp | native `AGENTS.md` + `RULES.md`, plus priority-ranked foreign providers (claude 80 … github 30); `SYSTEM.md`/`APPEND_SYSTEM.md` | — |
| opencode | `~/.config/opencode/AGENTS.md` → `~/.claude/CLAUDE.md`; project `AGENTS.md` → `CLAUDE.md` → `CONTEXT.md` | **`instructions[]`** (globs, abs paths, `~/`, URLs) |

**Translation friction.** Only codex and opencode let a *settings file* point at an arbitrary
instructions file. For claude code and copilot cli the package manager must **write a file at a
discovered path** — which means it is editing a human-maintained file (`CLAUDE.md`) rather than a
machine-owned one, and there is no per-package fencing. The natural mitigation is a package-owned
file plus an `@import` line (claude) or a dedicated `*.instructions.md` (copilot).

Note the cross-reading: **four of six harnesses read `CLAUDE.md`** (claude, copilot, pi, omp,
opencode — five, in fact; only codex does not). Dropping a `CLAUDE.md` is the closest thing to a
portable instruction mechanism that exists.

### 3.4 Tool permissions

| harness | persistable at user scope? | at project scope? | shape |
|---|---|---|---|
| claude code | ✅ `permissions.{allow,deny,ask}` | ✅ | `Tool(pattern)` strings, e.g. `Bash(git *)` |
| codex | ✅ `approval_policy` + `sandbox_mode` + `[sandbox_workspace_write]`, or `[permissions.<n>]` profiles | ✅ (trust-gated) | coarse modes + per-path read/write/deny + network domain globs. **No per-command allowlist.** |
| **copilot cli** | **❌ — `permissions` is enterprise-managed and silently ignored from `~/.copilot/settings.json`** | **❌** (`permissions` is not in the 14-key repo allowlist) | CLI flags only: `shell(git:*)`, `write(path)`, `url(…)`, `MCP(tool)`. `deniedUrls`/`allowedUrls` *are* persistable. |
| **pi** | **❌ — no allow/deny config exists at all** | **❌** | CLI `--tools` / `--exclude-tools` only; skill frontmatter `allowed-tools` (experimental) |
| omp | ✅ `tools.approvalMode` (default **`yolo`**), `tools.approval.<tool>`, ordered `bash.patterns` | ✅ | tiered + per-tool + regex-ish bash patterns |
| opencode | ✅ `permission` | ✅ | per-tool action or `Record<pattern, action>`, **last match wins** |

**This is the loudest gap in the whole survey.** A generic "allow `Bash(npm test)`" setting can
be honoured by claude, omp and opencode; codex can only approximate it with a coarse mode or a
path/network profile; **copilot cli and pi cannot persist it at all.** For those two the package
manager's only options are (a) emit a wrapper script / shell alias that adds `--allow-tool`
flags, (b) refuse, or (c) degrade to a documented no-op. Note also that matching semantics differ
even where the concept exists: claude is first-match-with-deny-precedence, opencode is
**last**-match-wins, omp's allow rules never apply to compound commands while its deny rules
match any segment.

### 3.5 MCP servers

| harness | container key | user file | project file | entry shape |
|---|---|---|---|---|
| claude code | `mcpServers` | `~/.claude.json` (top level = user, per-project entry = local) | `.mcp.json` | `{type, command, args, env, url, headers, timeout, oauth}` |
| codex | `mcp_servers` | **inside `~/.codex/config.toml`** | inside `.codex/config.toml` | TOML table; stdio vs http inferred from `command` vs `url`; **secrets only via `bearer_token_env_var`** |
| copilot cli | `mcpServers` | `~/.copilot/mcp-config.json` | `.mcp.json` **or** `.github/mcp.json` (first wins) | `{type: local\|stdio\|http\|sse, command, args, env, url, headers, tools, timeout}` |
| **pi** | **— none —** | | | **pi has no MCP support whatsoever** |
| omp | `mcpServers` | `~/.omp/agent/mcp.json` | `.omp/mcp.json` | `{type: stdio\|http\|sse, command, args, env, cwd, url, headers, enabled, timeout, auth, oauth}` |
| opencode | `mcp` | inside `opencode.json` | inside `opencode.json` | `{type: "local", command: string[]}` or `{type: "remote", url, headers, oauth}` |

**Translation friction.**
1. **pi has no equivalent at all.** The archive's polyfill-extension approach for pi MCP is the
   only route, and it is correct.
2. **opencode is the odd one out on stdio shape**: a single `command: ["npx","-y","x"]` array
   where everyone else uses `command: "npx"` + `args: [...]`. `additionalProperties: false`
   means a mistranslation is a hard error, not a warning.
3. **codex and opencode nest MCP inside the settings file**; claude, copilot and omp use a
   separate file. A package manager that merges "settings" and "MCP" as one operation will write
   to two different files depending on harness.
4. `env` on an MCP entry exists everywhere except opencode, which calls it `environment`, and
   codex, which additionally offers `env_vars`.

### 3.6 Environment variables

| harness | "set env for the agent" | notes |
|---|---|---|
| claude code | ✅ **`env: Record<string,string>`** | applied to every session and to subprocesses; `""` overrides a shell export |
| codex | ⚠️ `[shell_environment_policy] set = {…}` | this shapes the env **passed to shell commands the agent runs**, not the agent process; also `inherit`, `filters` |
| **copilot cli** | **❌ no equivalent** | only `--secret-env-vars` (strips values) and per-MCP `env` |
| **pi** | **❌ no equivalent** | `auth.json` entries may carry an `env` map for credential resolution only |
| omp | **UNCONFIRMED** | no general env-setting key was identified in the 449-key schema; per-MCP `env` exists |
| **opencode** | **❌ no equivalent** | `{env:VAR}` *reads* the environment; env maps exist only per-MCP / formatter / LSP |

**Only Claude Code has a real "set these environment variables" setting.** Codex's is adjacent
but semantically different. This concept does **not** translate. A generic `env` tier would have
to be implemented for the other five by wrapping the binary in a launcher script — which is a
package-manager design decision, not a settings translation.

### 3.7 Hooks

| harness | shell hooks? | where | shape |
|---|---|---|---|
| claude code | ✅ | `hooks` key in settings.json | `{Event: [{matcher, hooks: [{type, command, timeout}]}]}`, 31 events |
| codex | ✅ | `~/.codex/hooks.json`, `<repo>/.codex/hooks.json` | `{hooks: {Event: [{hooks: [{type, command, timeout}]}]}}`; needs `[features] hooks = true` and a `trusted_hash` in `[hooks.state]` |
| copilot cli | ✅ | `~/.copilot/hooks/*.json`, `.github/hooks/*.json`, or inline `hooks` key | `{version, hooks: {Event: [{type: "command", bash, timeoutSec}]}}` — note **`bash`** not `command`, **`timeoutSec`** not `timeout` |
| **pi** | **❌** | TypeScript extensions (`pi.on(...)`) | a `.sh` cannot be loaded |
| **omp** | **❌** | TS/JS modules at `.omp/hooks/{pre,post}/*` | loader gates on `.ts`/`.js` |
| **opencode** | **❌** | `plugin` (TS/JS) | |

Event *names* also diverge: claude has `PreToolUse`/`PostToolUse`/`SessionStart`/`Stop`/…;
copilot uses the same names plus `PostToolUseFailure`, `subagentStart`, `ErrorOccurred`,
`PermissionRequest`; codex uses snake_case internally (`pre_tool_use`, `permission_request`) in
its `[hooks.state]` keys while `hooks.json` uses PascalCase.

### 3.8 Skills, agents, commands — the `.agents/` convention

| harness | skills | subagents | commands |
|---|---|---|---|
| claude code | `~/.claude/skills/`, `.claude/skills/` | `.claude/agents/*.md` | `.claude/commands/*.md` |
| codex | `~/.codex/skills/` + `[skills]` config | `~/.codex/agents/` | `~/.codex/prompts/` |
| copilot cli | `.github/skills/`, **`.agents/skills/`**, `.claude/skills/`; `~/.copilot/skills/`, **`~/.agents/skills/`** | `.github/agents/*.agent.md`, `~/.copilot/agents/*.agent.md` | **none — feature does not exist** |
| pi | `~/.pi/agent/skills/`, **`~/.agents/skills/`**, `.pi/skills/`, **`.agents/skills/`** (all ancestors) | none native (extension only) | `prompts/*.md` |
| omp | `.omp/skills/`, `~/.omp/agent/skills/`, **`.agents/skills/`** (1 of 7 roots), also reads claude/codex/opencode/github roots | `.omp/agents/*.md`, `~/.omp/agent/agents/*.md` — **not** `.agents/agents/` | `.omp/commands/*.md`, `~/.omp/agent/commands/*.md` |
| opencode | `skills{paths[],urls[]}` config key | `{agent,agents}/**/*.md` in each config dir | `{command,commands}/**/*.md` |

**`.agents/skills/` is a genuine three-harness shared convention** (pi, omp, copilot cli) — the
archive's refcounted-shared-destination design for it is correct, and copilot should be added to
that refcount. `.agents/agents/` and `.agents/commands/` are **not** equally shared: omp does not
read `.agents/agents/` for task agents at all.

Custom **slash commands do not exist in copilot cli** at all — no equivalent, no workaround
short of a skill or a custom agent.

### 3.9 Credentials

| harness | location | format |
|---|---|---|
| claude code | `~/.claude/.credentials.json` (0600); **macOS Keychain instead** | JSON |
| codex | `${CODEX_HOME}/auth.json`; backend selectable `file\|keyring\|auto\|ephemeral`. MCP OAuth separately at `${CODEX_HOME}/.credentials.json` | JSON, `auth_mode` + literal `OPENAI_API_KEY` member |
| copilot cli | OS keychain; plaintext fallback in `~/.copilot/config.json` under `copilotTokens` | **the only harness that mixes creds into a config file** |
| pi | `~/.pi/agent/auth.json` (0600) | JSON, provider → `{type:"api_key",key}` \| `{type:"oauth",access,refresh,expires,accountId}`; `key` supports `!cmd` and `$VAR` |
| omp | `~/.omp/agent/agent.db` **SQLite**, table `auth_credentials` | multi-credential per provider, round-robin |
| opencode | `~/.local/share/opencode/auth.json` (0600) — **data dir, not config dir** | JSON, provider → `{type:"api"\|"oauth"\|"wellknown", …}` |

Every harness keeps credentials out of the settings file except copilot's plaintext fallback.
That is good news for the package manager: it never needs to read or preserve credentials while
merging settings — with the one copilot caveat that `~/.copilot/config.json` must be treated as
off-limits.

### 3.10 Merge semantics — what the package manager must not fight

| harness | user↔project merge | arrays |
|---|---|---|
| claude code | per-key override, managed > CLI > local > project > user | **permission rules merge across scopes**; other arrays and `env` do not |
| codex | recursive TOML deep merge; **project > profile > user**; project layer disabled entirely when untrusted, and 11 keys denylisted from project scope | deep merge |
| copilot cli | per-key override, managed > local > repo > user; repo limited to a **14-key allowlist**, `.claude/settings.json` to a 5-key one | deny-lists **union** ("repository can add, never remove") |
| pi | project deep-merges over global, after trust; `defaultProjectTrust` and `httpProxy` are global-only | resource arrays additive across scopes, first-found wins on name collision |
| omp | project deep-merges over global (cwd only, **no ancestor walk**) | **scalars *and* arrays replaced wholesale** |
| opencode | `mergeDeep` across ~9 sources | **arrays replaced**, except `instructions` (concat + dedup) and `plugin` (accumulated) |

**Consequences for a package manager doing fragment merges:**

1. **Array append is not a portable operation.** Adding one entry to a list is safe in claude
   (permissions), opencode (`instructions`) and pi (resource arrays); everywhere else a merge
   that rewrites an array clobbers the user's value. The merge engine must read-modify-write the
   *same-scope* file rather than relying on the harness to union scopes.
2. **Project scope is trust-gated in codex, pi and copilot.** A package deployed to project scope
   is inert until a human trusts the directory. The package manager should say so rather than
   report success.
3. **codex's project denylist and copilot's repo allowlist are hard fences.** Writing `model` to
   `.github/copilot/settings.json` works (it is one of the 14); writing `permissions` there is
   silently dropped. Writing `model_provider` to `.codex/config.toml` is refused.
4. **omp only ever writes global.** `omp config set` and `/settings` always target
   `~/.omp/agent/config.yml`; the only supported project write is a model-role assignment. A
   package manager writing `.omp/config.yml` directly is going outside what omp's own tooling
   does — legal, but it will not round-trip through omp's UI.
5. **Copilot reads `.claude/settings.json`.** A `hooks` fragment written for Claude Code at
   project scope is also picked up by Copilot CLI. Either exploit this deliberately or namespace
   around it, but do not be surprised by it.

---

## 4. Concepts that resist translation — the short list

Ordered by how much damage a naive generic tier would do.

1. **Environment variables.** Only Claude Code can set them from config. No equivalent in
   copilot, pi or opencode; codex's `shell_environment_policy` is a different thing wearing a
   similar name.
2. **Tool permission rules.** Not persistable *at all* in copilot cli or pi. Where it does exist,
   match semantics differ (first-match vs last-match), and codex's model is path/mode-based
   rather than command-pattern-based.
3. **Shell hooks.** Real in claude, codex, copilot. In pi, omp and opencode a "hook" is a
   TypeScript module — a shell script literally cannot be loaded. And the three that do support
   them disagree on JSON field names (`command`/`timeout` vs `bash`/`timeoutSec`) and nesting
   depth.
4. **MCP servers.** Absent entirely in pi. Shape-incompatible in opencode
   (`command: string[]`, `additionalProperties: false`). Lives in the settings file for codex and
   opencode but a separate file for the other three.
5. **"The model".** omp has no single model setting, only ten roles. Model *identifiers* are not
   portable across harnesses even when the key exists.
6. **Reasoning effort.** No top-level equivalent in opencode.
7. **Custom slash commands.** Do not exist in copilot cli.
8. **Subagents.** Not native in pi. In omp the `.agents/agents/` convention is deliberately not
   honoured, so the "shared `.agents` tree" intuition breaks exactly here.
9. **A settings key that points at an instruction file.** Exists in codex
   (`model_instructions_file`) and opencode (`instructions[]`); absent in claude and copilot,
   where the only route is writing a discovered filename.

---

## 5. Canonical paths, for the shared harness library

Identity-only surface (config dir, settings file, credential file), which is what
[#42](https://github.com/wiltaylor/aciddog/issues/42) scopes the shared library to:

| harness | config dir (user) | env override | settings file | credential store |
|---|---|---|---|---|
| claude | `~/.claude` | `CLAUDE_CONFIG_DIR` | `~/.claude/settings.json` | `~/.claude/.credentials.json`, macOS Keychain |
| codex | `~/.codex` | `CODEX_HOME` (must exist) | `~/.codex/config.toml` | `~/.codex/auth.json` |
| copilot | `~/.copilot` | `COPILOT_HOME` | `~/.copilot/settings.json` | OS keychain; fallback `~/.copilot/config.json` |
| pi | `~/.pi/agent` | `PI_CODING_AGENT_DIR` | `~/.pi/agent/settings.json` | `~/.pi/agent/auth.json` |
| omp | `~/.omp/agent` | `PI_CODING_AGENT_DIR`, `PI_CONFIG_DIR`, `OMP_PROFILE` | `~/.omp/agent/config.yml` | `~/.omp/agent/agent.db` (SQLite) |
| opencode | `~/.config/opencode` | `OPENCODE_CONFIG_DIR`, `OPENCODE_CONFIG` | `~/.config/opencode/opencode.json` | `~/.local/share/opencode/auth.json` |

Project-scope equivalents:

| harness | project settings | project MCP | project instructions |
|---|---|---|---|
| claude | `.claude/settings.json`, `.claude/settings.local.json` | `.mcp.json` | `CLAUDE.md`, `CLAUDE.local.md` |
| codex | `.codex/config.toml` | in that file | `AGENTS.md`, `AGENTS.override.md` |
| copilot | `.github/copilot/settings.json`, `.local.json` | `.mcp.json` or `.github/mcp.json` | `.github/copilot-instructions.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.github/instructions/*.instructions.md` |
| pi | `.pi/settings.json` | — | `AGENTS.md`/`CLAUDE.md`, `.pi/SYSTEM.md` |
| omp | `.omp/config.yml` | `.omp/mcp.json` | `.omp/AGENTS.md`, `.omp/RULES.md` (+ foreign providers) |
| opencode | `opencode.json[c]`, `.opencode/opencode.json` | in that file | `AGENTS.md` → `CLAUDE.md` → `CONTEXT.md` |

Windows/macOS notes: **only opencode is XDG-based** (and it uses `~/.config/opencode` on macOS
too). The other five put a dot-directory directly in `$HOME` / `%USERPROFILE%` on all platforms.
Claude Code is the only one that moves credentials to a platform store by default (macOS
Keychain); copilot uses the OS keychain on all platforms.

---

## 6. Prior-art disagreements

Every disagreement between the archived code in this working tree and current upstream. Read as
"fix before lifting".

### `aciddog-pkg/src/pkg/harness/codex.rs`

| claim | verdict |
|---|---|
| *"Codex CLI keeps everything under `~/.codex` … has no project-scope extension surface, so project deploys are unsupported"* | **WRONG.** `.codex/config.toml` is a first-class layer (trust-gated, with an 11-key denylist), and `<repo>/.codex/hooks.json` exists. Project deploys are possible; they should be gated on trust, not refused. |
| MCP fragment merged into `~/.codex/config.toml` under `mcp_servers` | **Correct.** |
| hooks written to `~/.codex/hooks.json` | **Correct**, but incomplete: modern codex also needs `[features] hooks = true` and records a `trusted_hash` per hook in `[hooks.state]` in `config.toml`. A hook installed without that handshake will not run. |
| `native_event`: `post_tool`/`notification` have no codex equivalent | **Stale.** The live `hooks.json` on this machine uses `PermissionRequest` and `PreToolUse`; codex's current event set is larger than the four mapped. Re-derive it. |

### `aciddog-pkg/src/pkg/harness/copilot.rs`

| claim | verdict |
|---|---|
| `settings_file` = `~/.copilot/settings.json`, JSON | **Correct** — and notable, because that is *not* where copilot's own auto-managed `config.json` lives. |
| *"Copilot CLI has no extension surface — settings fragments only"*, all components unsupported | **WRONG, comprehensively.** Copilot cli now supports skills (`.github/skills/`, **`.agents/skills/`**, `.claude/skills/`, `~/.copilot/skills/`, `~/.agents/skills/`), custom agents (`.github/agents/*.agent.md`, `~/.copilot/agents/*.agent.md`), MCP (`~/.copilot/mcp-config.json`, `.mcp.json`, `.github/mcp.json`), hooks (`~/.copilot/hooks/*.json`, `.github/hooks/*.json`) and plugins. Only **commands** are genuinely absent. |
| no project scope | **WRONG.** `.github/copilot/settings.json` + `.local.json`, with a 14-key allowlist. |

### `aciddog-pkg/src/pkg/harness/omp.rs`

| claim | verdict |
|---|---|
| settings at `~/.omp/agent/config.yml`, YAML | **Correct.** |
| *"omp resolves project config too, but the YAML config is global"* | **Half right.** `.omp/config.yml` is read (cwd only, no ancestor walk), but omp's own tooling only ever *writes* global. |
| MCP merged into `~/.omp/agent/config.yml` under `mcpServers` | **WRONG.** MCP lives in its own file: `.omp/mcp.json` (project) / `~/.omp/agent/mcp.json` (user). There is no `mcpServers` key in the config schema. |
| commands → `.agents/commands/<name>.md` | **Wrong destination.** Native is `.omp/commands/*.md` / `~/.omp/agent/commands/*.md`; `.agents/commands` is read only at lower provider priority. |
| agents → `.agents/agents/<name>.md` | **WRONG.** `.agents/agents/` is not a task-agent path at all. Native is `.omp/agents/*.md` / `~/.omp/agent/agents/*.md`. |
| skills → `.agents/skills/<name>` | **Correct but under-specified** — real, though one of seven roots and toggleable via `skills.enableAgentsUser`/`enableAgentsProject`. |
| hooks unsupported | **Correct in effect** — omp has no shell hooks; only TS/JS modules under `.omp/hooks/{pre,post}/`. |

### `aciddog-pkg/src/pkg/harness/pi.rs`

Substantially accurate. `~/.pi/agent` (user) / `.pi` (project), `settings.json`,
`prompts/<name>.md` for commands, `extensions/` auto-load, `.agents/skills` shared with omp, and
MCP/subagents/hooks requiring a polyfill extension — **all confirmed**. Two refinements: the env
override is `PI_CODING_AGENT_DIR` (worth honouring), and project-scope deploys are inert until
the directory is trusted (`~/.pi/agent/trust.json`).

### `aciddog-pkg/src/pkg/harness/claude.rs`

Accurate. `.claude/settings.json` at both scopes, MCP to `~/.claude.json` (user) / `.mcp.json`
(project), skills/agents/commands directories — all confirmed. The hook event map is a strict
subset of the 31 events Claude Code now supports; extend rather than replace.

### `aciddog-pkg/src/harnesses.rs`

Install commands verified against upstream: `@openai/codex`, `@github/copilot`,
`@earendil-works/pi-coding-agent`, `@oh-my-pi/pi-coding-agent` are the right npm packages.
**opencode is absent from the harness registry entirely** — the archive knows five harnesses,
[#42](https://github.com/wiltaylor/aciddog/issues/42) names six. There is no prior art to lift
for opencode.

### `aciddog-subman/src/dirs.rs` and the credential adapters

`aciddog-subman/src/harness/pi.rs` (`~/.pi/agent/auth.json`, flat provider map, oauth entry
`{type, refresh, access, expires, accountId}`) and `omp.rs` (`~/.omp/agent/agent.db`,
`auth_credentials(provider, credential_type, data, identity_key, …)`) both **match upstream
exactly** — the omp table schema was dumped live and every hypothesised column is present, plus
`id`, `disabled_cause`, `created_at`, `updated_at`. `aciddog-run/src/runner/creds.rs`'s
`claude → .claude/.credentials.json`, `codex → .codex/auth.json`, `pi → .pi/agent/auth.json` are
all correct. `aciddog-subman/src/provider.rs`'s note that copilot's token sits in
`~/.copilot/config.json` under `copilotTokens` is **confirmed**, and is now known to be a
*fallback* path — the default is the OS keychain, gated by the `storeTokenPlaintext` setting.

`aciddog-run/src/runner/trust.rs`'s trust-gate table (claude
`~/.claude.json` → `projects["<abs>"].hasTrustDialogAccepted`; codex
`~/.codex/config.toml` → `[projects."<abs>"] trust_level`) is **confirmed against codex source**,
including the important detail that codex resolves the cwd or the git repo root and nothing else.
What the archive did not know: **pi, omp and copilot all have trust gates too** —
`~/.pi/agent/trust.json`, omp's own trust store, and copilot's native folder-trust store — and
in all three cases an untrusted directory means project config is never read.

---

## 7. Explicitly unconfirmed

- **omp: whether any general "set environment variables" settings key exists.** Not identified in
  the 449-key schema; per-MCP `env` definitely exists.
- **copilot: whether `/etc/github-copilot/managed-settings.json` actually enforces `permissions`
  at runtime.** Schema-confirmed, not runtime-confirmed (would require writing to `/etc`).
- **copilot: the storage file for interactive "Always allow (this directory)" approvals.** Not a
  settings key and not in the global-state key set; likely `session-store.db` or the native
  folder-trust store.
- **copilot: whether workspace `.mcp.json` discovery walks up parent directories.**
- **codex: the literal string values of `CLIENT_ID_OVERRIDE_ENV_VAR`,
  `REFRESH_TOKEN_URL_OVERRIDE_ENV_VAR`, `REVOKE_TOKEN_URL_OVERRIDE_ENV_VAR`** — only the Rust
  identifiers were seen.
- **codex: MCP `startup_timeout_sec` (10) / `tool_timeout_sec` (60) defaults** — from the hosted
  docs, not found hardcoded in `mcp_types.rs`.
- **pi: any project-scoped `models.json` or `auth.json`.** Docs only ever cite the user path.
- **opencode: the format of the desktop-app settings blobs** (`opencode.settings.dat`,
  `opencode.global.dat`, `opencode.workspace.*.dat`).
- **Windows behaviour for pi and omp** is read from source (`homedir()` with no win32 branch),
  not observed on Windows.
- **Claude Code's full 142-key settings list** is reproduced only in part here; the schema at
  <https://json.schemastore.org/claude-code-settings.json> is the authority. A WebFetch summary of
  the docs page produced a plausible-looking but **fabricated** list of G–Z keys during this
  research — do not trust prose summaries of that page; fetch the schema.

---

## 8. Sources

**Claude Code** — <https://code.claude.com/docs/en/settings> ·
<https://code.claude.com/docs/en/memory> · <https://code.claude.com/docs/en/mcp> ·
<https://code.claude.com/docs/en/authentication> ·
<https://code.claude.com/docs/en/server-managed-settings> ·
<https://json.schemastore.org/claude-code-settings.json>

**Codex** — <https://github.com/openai/codex> ·
`codex-rs/core/config.schema.json` · `codex-rs/config/src/config_toml.rs` ·
`codex-rs/config/src/loader/mod.rs` · `codex-rs/config/src/loader/README.md` ·
`codex-rs/config/src/mcp_types.rs` · `codex-rs/config/src/shell_environment_policy.rs` ·
`codex-rs/core/src/agents_md.rs` · `codex-rs/login/src/auth/storage.rs` ·
`codex-rs/utils/home-dir/src/lib.rs` · <https://learn.chatgpt.com/docs/config-file/config-reference>

**Copilot CLI** — <https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference> ·
<https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers> ·
<https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-custom-instructions> ·
<https://docs.github.com/en/copilot/reference/custom-agents-configuration> ·
<https://github.com/github/copilot-cli> · shipped artifact `@github/copilot@1.0.78`
(`copilot help config|environment|permissions|commands`, `copilot mcp|skill|plugin --help`,
bundled `app.js`)

**pi** — <https://github.com/earendil-works/pi> ·
`packages/coding-agent/docs/{settings,usage,skills,extensions,packages,providers,security,models,prompt-templates,environment-variables,windows,containerization}.md` ·
`packages/coding-agent/README.md` · installed `@earendil-works/pi-coding-agent` `dist/config.js`,
`dist/core/resource-loader.js`

**omp** — <https://github.com/can1357/oh-my-pi> · <https://omp.sh> ·
`docs/{settings,config-usage,context-files,hooks,mcp-config,skills,task-agent-discovery,secrets,approval-mode,models,providers,environment-variables,system-prompt-customization,porting-from-pi-mono}.md` ·
`packages/utils/src/dirs.ts` · `packages/coding-agent/src/config/mcp-schema.json` ·
installed `@oh-my-pi/pi-coding-agent` (`omp config list --json`, live `agent.db` schema)

**opencode** — <https://opencode.ai/docs/config/> · <https://opencode.ai/config.json> ·
<https://opencode.ai/tui.json> · <https://opencode.ai/docs/rules/> ·
<https://opencode.ai/docs/permissions/> · <https://opencode.ai/docs/models/> ·
`sst/opencode` branch `dev`: `packages/opencode/src/config/{config,paths,managed,variable}.ts`,
`packages/opencode/src/session/instruction.ts`, `packages/opencode/src/auth/index.ts`,
`packages/core/src/{global,flag/flag}.ts`

**Local verification** — on-disk inspection of `~/.claude`, `~/.claude.json`, `~/.codex`,
`~/.copilot`, `~/.config/opencode`, `~/.pi/agent`, `~/.omp/agent` on the research machine.
