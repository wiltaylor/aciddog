# Research findings

Six investigations run while charting [the map](https://github.com/wiltaylor/aciddog/issues/42),
each answering a question a design decision was waiting on. They are **evidence, not design** —
every harness claim here was probed live rather than read about, and the docs quote schemas,
config files and command output verbatim so a design session can check the working rather than
trust the summary.

The design docs in [`../design/`](../design/) do not repeat these findings. When a doc's
**Open questions** or **Interface surface** turns on a harness fact, it cites the file here.

| Document | Question it answers | Binds |
|---|---|---|
| [`harness-mcp-and-tool-control.md`](harness-mcp-and-tool-control.md) | Can each harness be pointed at one MCP endpoint, and can its native tools be gated? | runner, toolbox, package manager |
| [`harness-config-and-settings.md`](harness-config-and-settings.md) | Where does each harness keep config and credentials, and what is portable between them? | package manager, runner |
| [`harness-tool-reduction.md`](harness-tool-reduction.md) | Can copilot cli and omp be reduced to the toolbox alone? | toolbox, runner |
| [`per-session-injection.md`](per-session-injection.md) | Can codex and copilot take hooks and MCP servers per invocation, without writing user config? | runner |
| [`agent-tool-signatures.md`](agent-tool-signatures.md) | What tool signatures do models already expect, and do any of them name a target machine? | remote control, toolbox |
| [`opencode.md`](opencode.md) | How does opencode differ from the common harness shape? | runner, package manager |

## The headline from each

- **MCP and tool control** — the single-endpoint chokepoint is one invocation on claude code
  (`--tools ""` empties the tool list outright) and nowhere near uniform elsewhere. The entire pi
  family has no external command hook at all, which makes the package manager's in-process
  polyfill load-bearing rather than optional. Codex's hooks **fail open** on a malformed response
  where copilot's fail closed.

- **Config and settings** — the generic settings tier is far less translatable than it looks.
  Only claude code can set environment variables from config. Two of six cannot persist a
  tool-permission rule at all: copilot's `permissions` key is enterprise-managed and *silently
  ignored* from user settings. All six now have project scope, and in three of them it is
  trust-gated, so a deploy is inert until a human trusts the directory.

- **Tool reduction** — the feared worst case does not obtain: all six harnesses can be reduced to
  the toolbox alone. Two traps on copilot: an *empty* `--available-tools` silently re-arms all 26
  built-ins, and the filter does not survive `--resume`. On omp, tool-list absence is not
  unreachability — `tools.xdev` mounts MCP tools as `xd://` devices driven through `write`.

- **Per-session injection** — the runner is a launcher, not a config mutator. Both codex and
  copilot take per-session hooks and MCP servers with zero writes to user config. Codex is
  **silently disarmed** without `--dangerously-bypass-hook-trust`, with no warning at any log
  level. copilot accepts both a native camelCase hook dialect and an undocumented
  Claude-Code-shaped PascalCase one, so one hook binary serves three harnesses.

- **Tool signatures** — every signature models already expect assumes a local, single,
  always-there, synchronous machine, and **none has a target parameter**. Three vendors have each
  already deviated to add one. Elevation has essentially no prior art anywhere.

- **opencode** — breaks the common harness shape in four ways: XDG-split rather than a home
  dotfile, no way to express multiple accounts on one provider, one WAL SQLite DB instead of
  per-session JSONL, and client/server, so driving it through a PTY would be strictly worse.

## Provenance

Each document was produced on its own throwaway branch, which remains on the remote if you want
the working history: `research/harness-mcp`, `research/harness-config`, `research/harness-reduction`,
`research/session-injection`, `research/tool-signatures`, `research/opencode`.
