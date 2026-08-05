# Agent tool signatures: what models already expect

Research for [#47](https://github.com/wiltaylor/aciddog/issues/47) (part of the map, [#42](https://github.com/wiltaylor/aciddog/issues/42)).
Feeds the **remote control** design and the **toolbox** provider protocol.

**Question.** The remote control tool is meant to "match common tool signatures so models have no
problems using it". This document establishes what those signatures actually *are*, verbatim, and
then sets out where remoteness breaks the assumptions baked into them.

**Method.** Primary sources only: Anthropic's tool docs on `platform.claude.com` (fetched as
`.md`), the generated JSON-Schema artefact shipped inside the `@anthropic-ai/claude-code` npm
package, Anthropic's own computer-use reference implementation, OpenAI's Stainless-generated SDK
types (generated from their OpenAPI spec) and the Codex source, Google's Gemini computer-use doc,
the MCP specification, and the reference MCP filesystem server. The `claude-api` skill was consulted
first for the Anthropic side and followed to its `shared/live-sources.md` URL table.

Fetched 2026-08-05. Where a doc is versioned by date suffix, that suffix is quoted so drift is
detectable.

---

## 0. The headline for the design

Every signature below was designed for a **local, single, always-there, low-latency, synchronous**
machine. Six assumptions are load-bearing and all six break when the target is remote. Detail in
§6; the short version:

1. **There is exactly one machine.** No mainstream file/shell tool takes a target argument. The
   only two counter-examples found are Codex's `environment_id` and Anthropic's own Chrome MCP
   `tabId` — and both are *required*, not optional, once more than one target exists.
2. **Paths are unqualified and their meaning is ambient.** `path` / `file_path` is a bare string
   with no authority component. Anthropic's editor tool even uses *relative* paths in its own
   examples; Claude Code demands *absolute* ones. Neither can express "which host".
3. **Working directory is implicit session state**, not a parameter — and the bash tool's whole
   contract is that `cd` persists.
4. **A tool call is one synchronous round trip that returns the whole result.** No streaming, no
   partial yield, no reconnection. Anthropic's bash tool doc says this outright.
5. **Session state lives client-side and is assumed durable** — the live shell process, and
   Claude Code's read-before-edit mtime ledger.
6. **Screen size is configured out-of-band at tool-definition time**, from `WIDTH`/`HEIGHT` env
   vars in Anthropic's own reference implementation. Nothing in the protocol discovers it.

---

## 1. Anthropic's client tools

Anthropic ships two kinds of tool: **server tools** that run on Anthropic's infrastructure, and
**client tools** where "Anthropic defines the schema but your application handles execution"
([Tool reference](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-reference.md)).
`bash`, the text editor, `computer` and `memory` are all **client** tools — which is precisely the
category a remote-control tool would be imitating.

The authoritative directory, verbatim from that page:

| Tool | `type` | Execution | Status |
| --- | --- | --- | --- |
| Memory tool | `memory_20250818` | Client | GA |
| Bash tool | `bash_20250124` | Client | GA |
| Text editor tool | `text_editor_20250728` `text_editor_20250124` | Client | GA |
| Computer use tool | `computer_20251124` `computer_20250124` | Client | Beta: `computer-use-2025-11-24` `computer-use-2025-01-24` |

The same page explains the versioning scheme, which is worth copying wholesale for a capability
tool: `_YYYYMMDD` suffixes, old versions stay live, and the *relationship* between versions is
declared — "capability-keyed", "model-keyed", "variant, not version", or "legacy".

### 1.1 `bash` — `bash_20250124`

Source: [Bash tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/bash-tool.md).

The tool definition is two fields and the name is fixed:

```json
{
  "type": "bash_20250124",
  "name": "bash"
}
```

> "A bash tool definition has two required fields, `type` and `name`, and the `name` must be `bash`.
> The tool is schema-less: you don't provide an `input_schema`, because the schema is built into
> Claude's model and can't be modified."

Inputs Claude emits:

| Parameter | Required | Description |
| --- | --- | --- |
| `command` | Yes\* | The bash command to run |
| `restart` | No | Set to `true` to restart the bash session |

\* Required unless using `restart`.

```json
{ "command": "ls -la *.py" }
```

```json
{ "restart": true }
```

Semantics that matter more than the schema:

- **One long-lived shell.** "Your application keeps one bash process alive across tool calls, so
  state persists between commands. The working directory, environment variables, and any files a
  command creates are still there for the next command."
- **`restart` is a hard reset.** "A restarted session starts clean: the working directory,
  environment variables, and any running processes are gone."
- **Session ownership is the caller's.** "The API is stateless. Nothing about your shell session
  travels between requests, so your application decides when the session starts, how long it lives,
  and when to restart it."
- **stdout and stderr are returned interleaved**, as one string, in a `tool_result` block.
- **There is no timeout parameter.** "Claude determines which command to run. Your application owns
  everything else: the shell process, the timeout, and the safety checks." The doc's own worked
  error is `"Error: command did not finish within 30 seconds"` with `is_error: true`.
- Declared limitations, verbatim: no interactive commands; no GUI; "Session scope: Bash session
  state is client-side. Your application is responsible for maintaining the shell session between
  turns."; "Output limits: The API doesn't truncate tool results (an oversized request is
  rejected). Truncate large outputs in your application"; **"No streaming: Output reaches Claude
  only when your application returns the `tool_result` in the next request."**

Versions: `bash_20250124` needs no beta header and is accepted by every model from Sonnet 3.7
onward. `bash_20241022` exists only for the retired Oct-2024 Sonnet 3.5 under
`anthropic-beta: computer-use-2024-10-22`. There is no third variant — the shape has been stable
since October 2024.

Token cost of the definition (from the same page): 325 tokens on Opus 5 / 4.8 / 4.7, 244 on Opus 4.6
and earlier.

### 1.2 Text editor — `text_editor_20250728`, name `str_replace_based_edit_tool`

Source: [Text editor tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/text-editor-tool.md).

```json
{
  "type": "text_editor_20250728",
  "name": "str_replace_based_edit_tool",
  "max_characters": 10000
}
```

`max_characters` is optional, controls truncation when viewing large files, and "is only compatible
with `text_editor_20250728` and later versions". Also schema-less: "you don't need to provide an
input schema as with other tools; the schema is built into Claude's model and can't be modified."

Four commands, dispatched on `command`:

**`view`**
- `command`: must be `"view"`
- `path`: the path to the file **or directory** to view
- `view_range` (optional): "An array of two integers specifying the start and end line numbers to
  view. Line numbers are 1-indexed, and -1 for the end line means read to the end of the file. This
  parameter only applies when viewing files, not directories."

```json
{ "command": "view", "path": "primes.py" }
```
```json
{ "command": "view", "path": "src/" }
```

**`str_replace`**
- `command`: `"str_replace"`
- `path`
- `old_str`: "The text to replace (must match exactly, including whitespace and indentation)"
- `new_str`

```json
{
  "command": "str_replace",
  "path": "primes.py",
  "old_str": "for num in range(2, limit + 1)",
  "new_str": "for num in range(2, limit + 1):"
}
```

**`create`**
- `command`: `"create"`
- `path`
- `file_text`: the content to write

**`insert`**
- `command`: `"insert"`
- `path`
- `insert_line`: "The line number after which to insert the text (0 for beginning of file)"
- `insert_text`

Version history, verbatim from the page's change log:

| Date | Version | Change |
| --- | --- | --- |
| 2025-07-28 | `text_editor_20250728` | adds optional `max_characters`; "otherwise identical to `text_editor_20250429`" |
| 2025-04-29 | `text_editor_20250429` | Claude 4 release; **removes the `undo_edit` command**; tool renamed to `str_replace_based_edit_tool` |
| 2025-03-13 | `text_editor_20250124` | Sonnet 3.7; "identical capabilities to the previous version" |
| 2024-10-22 | `text_editor_20241022` | initial release; `view`, `create`, `str_replace`, `insert`, `undo_edit` |

Note the tool *name* changed with the 2025-04-29 version — from `str_replace_editor` to
`str_replace_based_edit_tool`. `text_editor_20250728` and `text_editor_20250124` are described in
the tool reference as **model-keyed**, not successive: 20250728 for Claude 4+, 20250124 for earlier.

**The path is a bare string with no stated absoluteness requirement**, and every example in the doc
uses a *relative* path (`primes.py`, `src/`, `utils/helpers.py`). The doc's advice on paths is
addressed to the human prompter, not to the schema: "Be explicit about file paths … Specify file
paths clearly when needed". This matters in §6.

### 1.3 `computer` — `computer_20251124` / `computer_20250124`

Source: [Computer use tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool.md).
Beta headers: `computer-use-2025-11-24` (Opus 5, Sonnet 5, Opus 4.8/4.7/4.6, Sonnet 4.6, Opus 4.5)
and `computer-use-2025-01-24` (Sonnet 4.5, Haiku 4.5, Opus 4.1, Sonnet 4, Opus 4).

Tool definition:

```json
{
  "type": "computer_20251124",
  "name": "computer",
  "display_width_px": 1024,
  "display_height_px": 768,
  "display_number": 1
}
```

| Parameter | Required | Description |
| --- | --- | --- |
| `type` | Yes | Tool version (`computer_20251124` or `computer_20250124`) |
| `name` | Yes | Must be "computer" |
| `display_width_px` | Yes | Display width in pixels |
| `display_height_px` | Yes | Display height in pixels |
| `display_number` | No | Display number for X11 environments |
| `enable_zoom` | No | Enable zoom action (`computer_20251124` only). Default `false` |

Also schema-less. Actions, by version:

- **All versions:** `screenshot`, `left_click`, `type`, `key`, `mouse_move`.
- **`computer_20250124` and later:** `scroll`, `left_click_drag`, `right_click`, `middle_click`,
  `double_click`, `triple_click`, `left_mouse_down`, `left_mouse_up`, `hold_key`, `wait`.
- **`computer_20251124`:** all of the above plus `zoom` — "View a specific region of the screen at
  full resolution. Requires `enable_zoom: true` in tool definition. Takes a `region` parameter with
  coordinates `[x1, y1, x2, y2]` defining top-left and bottom-right corners".

Payloads, verbatim:

```json
{ "action": "screenshot" }
```
```json
{ "action": "left_click", "coordinate": [500, 300] }
```
```json
{ "action": "type", "text": "Hello, world!" }
```
```json
{ "action": "scroll", "coordinate": [500, 400], "scroll_direction": "down", "scroll_amount": 3 }
```
```json
{ "action": "zoom", "region": [100, 200, 400, 350] }
```
```json
{ "action": "left_click", "coordinate": [500, 300], "text": "shift" }
```

**Coordinate convention: absolute integer pixels, `[x, y]`, origin top-left, in the space of the
image you actually sent.** Modifier keys ride on the `text` parameter of click and scroll actions —
"accepts modifier keys such as `shift`, `ctrl`, `alt`, and `super` (for the Command/Windows key)" —
which is distinct from `hold_key`, which holds a key for a `duration` in seconds.

The screenshot comes back as an image block inside the tool result:

```json
{
  "role": "user",
  "content": [
    {
      "type": "tool_result",
      "tool_use_id": "toolu_01A09q90qw90lq917835lq9",
      "content": [
        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo..." } }
      ]
    }
  ]
}
```

#### Screen size and scaling — the part that generalises worst

The docs are explicit that the *caller* owns scaling:

> "The API downscales oversized images before Claude sees them, and Claude returns coordinates for
> the image it sees, so relying on the server-side downscale leaves you without the scale factor you
> need to map those coordinates back to your screen."

Limits vary by model: **Opus 5, Sonnet 5, Opus 4.8 and Opus 4.7 accept up to 2576 px on the long
edge; earlier models up to 1568 px and ~1.15 megapixels total.** Above the separate request limits
(e.g. >8000 px on a side) the image is rejected outright rather than downscaled.

The prescribed helper:

```python
def get_scale_factor(width, height):
    """Calculate scale factor to meet API constraints."""
    long_edge = max(width, height)
    total_pixels = width * height
    long_edge_scale = 1568 / long_edge
    total_pixels_scale = math.sqrt(1_150_000 / total_pixels)
    return min(1.0, long_edge_scale, total_pixels_scale)
```

…then "resize the screenshot before sending it, set `display_width_px`/`display_height_px` to the
resized dimensions, and scale Claude's returned coordinates back to the original screen space".

The failure-mode table is the clearest statement of the invariant:

| Symptom | Likely cause |
| --- | --- |
| Clicks consistently offset in one direction | `display_width_px`/`display_height_px` don't match the image dimensions actually sent |
| Clicks land in the right area but miss the target | Target very small, detail lost downscaling a 4K+ source, or aspect ratio distorted |
| Accuracy consistently poor | Resolution too low — "Try 1280x720 as a baseline" |

Recommended resolutions: 1024x768 or 1280x720 for desktop, 1280x800 or 1366x768 for web, "Avoid
resolutions above 1920x1080".

Prompt-cache guidance worth lifting for any screenshot-producing remote tool: screenshots run
"roughly 1,000–1,800 input tokens each"; prune them "in *batches*, not one each turn. Dropping a
screenshot every turn changes the prefix every turn and invalidates the cache. A reasonable default
is to keep the last three screenshots and prune every 25 turns".

Declared limitation #1 is latency: "The current computer use latency for human-AI interactions might
be too slow compared to regular human-directed computer actions. Focus on use cases where speed
isn't critical".

#### Where the screen size actually comes from

Anthropic's own [reference implementation](https://github.com/anthropics/anthropic-quickstarts/tree/main/computer-use-demo)
(`computer_use_demo/tools/computer.py`) reads it from the environment:

```python
self.width = int(os.getenv("WIDTH") or 0)
self.height = int(os.getenv("HEIGHT") or 0)
assert self.width and self.height, "WIDTH, HEIGHT must be set"
if (display_num := os.getenv("DISPLAY_NUM")) is not None:
    self.display_num = int(display_num)
    self._display_prefix = f"DISPLAY=:{self.display_num} "
```

and scales to a fixed target table rather than by the megapixel formula:

```python
MAX_SCALING_TARGETS: dict[str, Resolution] = {
    "XGA":   Resolution(width=1024, height=768),   # 4:3
    "WXGA":  Resolution(width=1280, height=800),   # 16:10
    "FWXGA": Resolution(width=1366, height=768),   # ~16:9
}
```

`scale_coordinates(ScalingSource.API, ...)` scales model coordinates *up* to screen space and
raises `ToolError(f"Coordinates {x}, {y} are out of bounds")` past the edge;
`ScalingSource.COMPUTER` scales screen coordinates *down* for the model. **There is no protocol
message anywhere that discovers the display size** — it is an env var read at process start and
frozen into the tool definition.

The same file reveals a documentation/implementation disagreement worth knowing about: the docs say
modifier keys for clicks go in `text`, but `ComputerTool20250124.__call__` accepts a separate `key`
argument for click modifiers and uses `text` only for scroll modifiers. Anything imitating this
signature should accept both.

### 1.4 `memory` — `memory_20250818`

Source: [Memory tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool.md).
Relevant because it is the closest existing thing to a *capability tool* in the map's sense: a
client tool whose backing store is entirely the implementer's.

```json
{ "type": "memory_20250818", "name": "memory" }
```

Six commands, same vocabulary as the text editor plus two: `view`, `create`, `str_replace`,
`insert`, `delete`, `rename`. The reference handler's wire shape (from the Go example in the doc):

```go
Command    string `json:"command"`
Path       string `json:"path"`
FileText   string `json:"file_text"`
OldStr     string `json:"old_str"`
NewStr     string `json:"new_str"`
InsertLine int    `json:"insert_line"`
InsertText string `json:"insert_text"`
OldPath    string `json:"old_path"`
NewPath    string `json:"new_path"`
```

Two design ideas transfer directly:

- **A virtual root.** "The `/memories` path is a prefix that your handler maps onto real storage,
  such as a per-user directory or keys in a database." All operations must be rejected outside it.
  This is the cleanest precedent for a *remote* namespace: the model addresses a logical prefix and
  the implementation maps it onto whatever is really there.
- **`view` returns line-numbered content** — the reference handlers emit
  `"Here's the content of {path} with line numbers:\n     1\t..."` — which is what makes
  line-addressed follow-ups (`insert_line`, `view_range`) work at all.

### 1.5 Managed Agents — the `read`/`write`/`edit`/`glob`/`grep` naming

Source: [Managed Agents / Tools](https://platform.claude.com/docs/en/managed-agents/tools.md).
The server-hosted agent toolset `agent_toolset_20260401` names its tools:

| Tool | Name | Description |
| --- | --- | --- |
| Bash | `bash` | Execute bash commands in a shell session |
| Read | `read` | Read a file from the sandbox filesystem |
| Write | `write` | Write a file to the sandbox filesystem |
| Edit | `edit` | Perform string replacement in a file |
| Glob | `glob` | Fast file pattern matching using glob patterns |
| Grep | `grep` | Text search using regex patterns |
| Web fetch | `web_fetch` | Fetch content from a URL |
| Web search | `web_search` | Search the web for information |

Configuration shape (per-tool enable + permission policy):

```json
{
  "tools": [
    {
      "type": "agent_toolset_20260401",
      "default_config": { "enabled": true },
      "configs": [ { "name": "bash", "permission_policy": { "type": "always_ask" } } ]
    }
  ]
}
```

Two facts worth carrying into the toolbox design:

- **Output overflow spills to a file, not to truncation:** "When a tool output exceeds 100,000
  characters (about 25,000 tokens), it is automatically written to a file in the sandbox. The model
  receives a truncated preview with the file path and can read the full content from there."
- `always_ask` pauses the session and waits for a `tool_confirmation` event carrying the
  `tool_use_id`; a denial may carry a `message` that is delivered to the agent.

The page names the tools but does **not** publish their parameter schemas. For those, the primary
artefact is the Claude Code package.

---

## 2. File IO: the exact parameter names models expect

The `read`/`write`/`edit`/`glob`/`grep` family is not documented as JSON Schema on
platform.claude.com. It *is* shipped as a generated schema artefact inside the
`@anthropic-ai/claude-code` npm package: `sdk-tools.d.ts`, header
"This file was automatically generated by json-schema-to-typescript … JSON Schema definitions for
Claude CLI tool inputs". Quotations below are from **`@anthropic-ai/claude-code` v2.1.63**,
`sdk-tools.d.ts`. (The same types are documented as `ToolInputSchemas` / `ToolOutputSchemas` in the
[Agent SDK TypeScript reference](https://platform.claude.com/docs/en/agent-sdk/typescript).)

This is the shape a model that has been anywhere near Claude Code will reach for.

### 2.1 Read

```ts
export interface FileReadInput {
  /** The absolute path to the file to read */
  file_path: string;
  /** The line number to start reading from. Only provide if the file is too large to read at once */
  offset?: number;
  /** The number of lines to read. Only provide if the file is too large to read at once. */
  limit?: number;
  /** Page range for PDF files (e.g., "1-5", "3", "10-20"). Only applicable to PDF files. Maximum 20 pages per request. */
  pages?: string;
}
```

So: **`file_path`, not `path`. `offset`/`limit` in *lines*, both optional, 1-indexed. Absolute
required.** (`pages` is new since v2.0.31, which had only `file_path`/`offset`/`limit`.)

### 2.2 Write

```ts
export interface FileWriteInput {
  /** The absolute path to the file to write (must be absolute, not relative) */
  file_path: string;
  /** The content to write to the file */
  content: string;
}
```

`content`, not `file_text`. Two fields, no mode, no encoding, no create/overwrite discriminator.

### 2.3 Edit

```ts
export interface FileEditInput {
  /** The absolute path to the file to modify */
  file_path: string;
  /** The text to replace */
  old_string: string;
  /** The text to replace it with (must be different from old_string) */
  new_string: string;
  /** Replace all occurrences of old_string (default false)  */
  replace_all?: boolean;
}
```

`old_string`/`new_string` — note the divergence from the API-level editor tool's
`old_str`/`new_str` and from MCP's `oldText`/`newText`. Three spellings of the same idea.

### 2.4 Glob

```ts
export interface GlobInput {
  /** The glob pattern to match files against */
  pattern: string;
  /** The directory to search in. If not specified, the current working directory will be used.
   *  IMPORTANT: Omit this field to use the default directory. DO NOT enter "undefined" or "null" -
   *  simply omit it for the default behavior. Must be a valid directory path if provided. */
  path?: string;
}
```

### 2.5 Grep

```ts
export interface GrepInput {
  /** The regular expression pattern to search for in file contents */
  pattern: string;
  /** File or directory to search in (rg PATH). Defaults to current working directory. */
  path?: string;
  /** Glob pattern to filter files (e.g. "*.js", "*.{ts,tsx}") - maps to rg --glob */
  glob?: string;
  /** Output mode: "content" shows matching lines ..., "files_with_matches" shows file paths ...,
   *  "count" shows match counts .... Defaults to "files_with_matches". */
  output_mode?: "content" | "files_with_matches" | "count";
  "-B"?: number;      // lines before each match (rg -B)
  "-A"?: number;      // lines after each match (rg -A)
  "-C"?: number;      // alias for context
  context?: number;   // lines before and after (rg -C)
  "-n"?: boolean;     // show line numbers (rg -n). Defaults to true.
  "-i"?: boolean;     // case insensitive (rg -i)
  /** File type to search (rg --type). Common types: js, py, rust, go, java, etc. */
  type?: string;
  /** Limit output to first N lines/entries, equivalent to "| head -N". Defaults to 0 (unlimited). */
  head_limit?: number;
  /** Skip first N lines/entries before applying head_limit ... Defaults to 0. */
  offset?: number;
  /** Enable multiline mode where . matches newlines (rg -U --multiline-dotall). Default: false. */
  multiline?: boolean;
}
```

Grep is explicitly a **ripgrep façade** — the parameter names *are* the rg flags, literally
including the leading hyphens as JSON keys. Any reimplementation that does not shell out to `rg`
has to reproduce rg semantics.

### 2.6 Bash (Claude Code variant)

```ts
export interface BashInput {
  /** The command to execute */
  command: string;
  /** Optional timeout in milliseconds (max 600000) */
  timeout?: number;
  /** Clear, concise description of what this command does in active voice. ... */
  description?: string;
  /** Set to true to run this command in the background. Use TaskOutput to read the output later. */
  run_in_background?: boolean;
  /** Set this to true to dangerously override sandbox mode and run commands without sandboxing. */
  dangerouslyDisableSandbox?: boolean;
}
```

This is the *harness* bash, and it differs from the API-level `bash_20250124` in exactly the ways a
long-running local agent needs: an explicit `timeout` (ms, capped at 600000 = 10 min), a
`run_in_background` escape hatch paired with a separate `TaskOutput`/`TaskStop` pair keyed by
`task_id`, and a sandbox override. There is **no** `restart` and **no** `cwd`.

### 2.7 Output schemas

The same file publishes output schemas — useful because they show what a tool result is expected to
*carry* beyond text:

```ts
export interface GlobOutput {
  durationMs: number;
  numFiles: number;
  filenames: string[];
  /** Whether results were truncated (limited to 100 files) */
  truncated: boolean;
}

export interface GrepOutput {
  mode?: "content" | "files_with_matches" | "count";
  numFiles: number;
  filenames: string[];
  content?: string;
  numLines?: number;
  numMatches?: number;
  appliedLimit?: number;
  appliedOffset?: number;
}
```

`FileEditOutput` / `FileWriteOutput` return `structuredPatch` (an array of
`{oldStart, oldLines, newStart, newLines, lines}` hunks), `originalFile`, and an optional `gitDiff`.
Note `userModified: boolean` on `FileEditOutput` — the harness may hand the model back an edit the
*user* altered. Every explicit truncation is *reported* (`truncated`, `appliedLimit`,
`appliedOffset`) rather than silent.

### 2.8 The read-before-edit invariant

Claude Code's Edit tool refuses to run against a file it has not seen this session. From
`@anthropic-ai/claude-code` v2.1.63 `cli.js`, two literal strings:

> "before editing. This tool will error if you attempt an edit without reading the file."

> "has been modified since read, either by the user or by a linter. Read it again before attempting
> to write it."

This is **client-held, per-session state keyed on (path, mtime/content)** and it is invisible in the
schema. It is the single most remote-hostile piece of the file IO contract (§6.5).

---

## 3. Other widely used agent tooling

### 3.1 OpenAI — Responses API

Types below are from `openai/openai-python` `src/openai/types/responses/`, each file headed
"File generated from our OpenAPI spec by Stainless" — i.e. mechanically derived from the API's own
schema. The full `ToolParam` union currently includes `computer`, `computer_use_preview`,
`local_shell`, `function_shell`, `apply_patch`, `code_interpreter`, `mcp`, `file_search`,
`web_search`, `tool_search`, `namespace`, `custom`, `programmatic_tool_calling`, `image_generation`.

**Shell, old form (`local_shell`).** Declaration is bare `{"type": "local_shell"}`; the call carries:

```python
class LocalShellCallAction(BaseModel):
    """Execute a shell command on the server."""
    command: List[str]                     # The command to run.
    env: Dict[str, str]                    # Environment variables to set for the command.
    type: Literal["exec"]
    timeout_ms: Optional[int] = None       # Optional timeout in milliseconds for the command.
    user: Optional[str] = None             # Optional user to run the command as.
    working_directory: Optional[str] = None # Optional working directory to run the command in.
```

**Shell, current form (`function_shell` → `shell_call`).** This is the interesting one:

```python
class Action(BaseModel):
    """The shell commands and limits that describe how to run the tool call."""
    commands: List[str]
    max_output_length: Optional[int] = None   # max characters to return from each command
    timeout_ms: Optional[int] = None

Environment: TypeAlias = Union[ResponseLocalEnvironment, ResponseContainerReference, None]

class ResponseLocalEnvironment(BaseModel):
    type: Literal["local"]

class ResponseContainerReference(BaseModel):
    container_id: str
    type: Literal["container_reference"]
```

**OpenAI has already had to solve "which machine".** The shell call carries a discriminated
`environment` that is either `{"type": "local"}` or
`{"type": "container_reference", "container_id": "..."}`. This is the single closest precedent for
a remote-control tool's target selector.

**`apply_patch`** replaces edit/write/create with one diff-shaped operation:

```python
class OperationCreateFile(BaseModel):
    diff: str            # Diff to apply.
    path: str            # Path of the file to create.
    type: Literal["create_file"]

class OperationDeleteFile(BaseModel):
    path: str
    type: Literal["delete_file"]

class OperationUpdateFile(BaseModel):
    diff: str
    path: str
    type: Literal["update_file"]
```

`path`, and a `diff` string — a third convention alongside string-replace and whole-file write.

**Computer use.** Two tool types coexist. The older, still-current preview form declares the
display:

```python
class ComputerUsePreviewToolParam(TypedDict, total=False):
    display_height: Required[int]
    display_width: Required[int]
    environment: Required[Literal["windows", "mac", "linux", "ubuntu", "browser"]]
    type: Required[Literal["computer_use_preview"]]
```

The newer one does not declare anything at all: `ComputerToolParam` is just
`{"type": "computer"}`. Note `environment` — OpenAI tells the model *what kind of machine* it is
driving; Anthropic does not.

Actions on `computer_call` (discriminated on `type`, and note `actions` — "Flattened batched
actions", i.e. more than one action per call):

| type | fields |
| --- | --- |
| `click` | `button: "left"\|"right"\|"wheel"\|"back"\|"forward"`, `x: int`, `y: int`, `keys?: string[]` |
| `double_click` | `x`, `y`, `keys?` |
| `drag` | `path: [{x, y}, ...]`, `keys?` |
| `keypress` | `keys: string[]` |
| `move` | `x`, `y`, `keys?` |
| `screenshot` | — |
| `scroll` | `x`, `y`, `scroll_x: int`, `scroll_y: int`, `keys?` |
| `type` | `text: string` |
| `wait` | — |

Plus `pending_safety_checks: [{id, code, message}]` on every computer call — an in-band
human-confirmation channel Anthropic handles with a classifier instead.

**Agreements with Anthropic:** absolute integer pixels; top-left origin; `screenshot`, `type`,
`scroll`, `wait` by those names; text typing via a `text` string.
**Disagreements:** flat `x`/`y` instead of `coordinate: [x, y]`; one `click` with a `button` enum
instead of `left_click`/`right_click`/`middle_click`; `keys: string[]` instead of a `text` string
for modifiers and key presses; `drag` takes a whole `path` array instead of
`start_coordinate`+`coordinate`; scroll is a pixel delta (`scroll_x`/`scroll_y`) instead of
`scroll_direction` + tick `scroll_amount`.

### 3.2 OpenAI Codex CLI

Source: `openai/codex`, `codex-rs/core/src/tools/handlers/shell_spec.rs`. Codex ships three
shell-ish tools and their schemas are built in Rust, which makes the intent legible.

`shell_command` — the simple one:

```
name: "shell_command"
required: ["command"]
  command:    string  "Shell script to run in the user's default shell."
  workdir:    string  "Working directory for the command. Defaults to the turn cwd."
  timeout_ms: number  "Maximum command runtime. Defaults to 10000 ms."
  login:      boolean "True runs with login shell semantics; false disables them. Defaults to true."
```

with the description carrying an explicit instruction: *"Always set the `workdir` param when using
the shell_command function. Do not use `cd` unless absolutely necessary."* — i.e. Codex deliberately
made cwd a **per-call parameter** and told the model to stop relying on session state.

`exec_command` — the interactive/long-running one:

```
name: "exec_command"     description: "Runs a command in a PTY, returning output or a session ID for ongoing interaction."
required: ["cmd"]
  cmd:               string  "Shell command to execute."
  workdir:           string  "Working directory for the command. Defaults to the turn cwd."
  tty:               boolean "True allocates a PTY for the command; false or omitted uses plain pipes."
  yield_time_ms:     number  "Wait before yielding output. Defaults to 10000 ms; effective range is 250-30000 ms."
  max_output_tokens: number  "Output token budget. Defaults to 10000 tokens; larger requests may be capped by policy."
  shell:             string  "Shell binary to launch. Defaults to the user's default shell."
  login:             boolean
  environment_id:    string  "Environment id from <environment_context>. Omit to use the primary environment."
```

`write_stdin` — the continuation:

```
name: "write_stdin"      description: "Writes characters to an existing unified exec session and returns recent output."
required: ["session_id"]
  session_id:        number "Identifier of the running unified exec session."
  chars:             string "Bytes to write to stdin. Defaults to empty, which polls without writing."
  yield_time_ms:     number "Non-empty writes default to 250 ms and cap at 30000 ms; empty polls wait 5000-300000 ms by default."
  max_output_tokens: number
```

Shared output schema, verbatim from the same file:

```json
{
  "properties": {
    "chunk_id":          { "description": "Chunk identifier included when the response reports one." },
    "wall_time_seconds": { "description": "Elapsed wall time spent waiting for output in seconds." },
    "exit_code":         { "description": "Process exit code when the command finished during this call." },
    "session_id":        { "description": "Session identifier to pass to write_stdin when the process is still running." },
    "original_token_count": { "description": "Approximate token count before output truncation." },
    "output":            { "description": "Command output text, possibly truncated." }
  },
  "required": ["wall_time_seconds", "output"]
}
```

This is the most remote-aware shell signature in circulation and every field earns its place:
`yield_time_ms` bounds how long the *call* blocks (as distinct from how long the *command* runs),
`session_id` makes the still-running process addressable, `exit_code` is optional precisely because
the call may return before the command finishes, `max_output_tokens` + `original_token_count` make
truncation explicit and quantified, and `wall_time_seconds` tells the model how much real time it
just spent.

### 3.3 Codex's remote-environment model

Codex is also the only agent CLI found that treats "several machines" as a first-class concept.
From `codex-rs/core/src/context/environments_instructions.rs`, injected as a developer message:

> "## Execution environments
> Execution environments are separate machines or workspaces with their own files, shell, and
> installed capabilities. `<environment_context>` lists the environments selected for this task.
>
> An environment marked `starting` is not yet usable. Its files, commands, AGENTS.md instructions,
> skills, plugins, and MCP tools may become available when startup completes.
>
> Wait only when the current task needs that environment. Continue using tools that are already
> available for unrelated work."

And a dedicated readiness tool, `codex-rs/core/src/tools/handlers/wait_for_environment.rs`:

```
name: "wait_for_environment"
required: ["environment_id"]
  environment_id: string  "The exact environment ID marked as `starting` in `<environment_context>`."
description (default): "Wait for a selected execution environment marked as `starting` to become
available. Use this when the current task needs that environment's files, commands, or installed
capabilities. Do not wait if the task can be completed using tools already available, such as
connectors. Waiting may take several minutes and blocks other tool calls. If startup fails,
continue without that environment."
```

Note the budget discipline: the tool description and the `environment_id` description together may
not exceed 1,024 UTF-8 bytes and the serialized spec may not exceed 1,000 bytes, else the host's
custom text is discarded for Codex's defaults. Model-facing prose is treated as a scarce resource.

### 3.4 Google Gemini computer use

Source: [Gemini API — Computer use](https://ai.google.dev/gemini-api/docs/computer-use).
Declaration:

```json
{ "type": "computer_use", "environment": "browser", "excluded_predefined_functions": ["drag_and_drop"] }
```

Three environments in Gemini 3.x: `ENVIRONMENT_BROWSER`, `ENVIRONMENT_MOBILE`, `ENVIRONMENT_DESKTOP`,
each with a different predefined function list. Browser actions:

| Command | Arguments |
| --- | --- |
| `click`, `double_click`, `triple_click`, `middle_click`, `right_click`, `mouse_down`, `mouse_up`, `move` | `y: int (0-999)`, `x: int (0-999)`, `intent: str` |
| `type` | `text: str`, `press_enter: bool` (default `false`), `intent: str` |
| `drag_and_drop` | `start_y`, `start_x`, `end_y`, `end_x` (all 0-999), `intent: str` |
| `wait` | `seconds: int` (default 1), `intent: str` |
| `press_key`, `key_down`, `key_up` | `key: str`, `intent: str` |
| `hotkey` | `keys: List[str]`, `intent: str` |
| `take_screenshot` | `intent: str` |
| `scroll` | `y`, `x`, `direction: "up"\|"down"\|"left"\|"right"`, `magnitude_in_pixels: int` (0-999, default 300), `intent: str` |
| `go_back`, `go_forward` | `intent: str` |
| `navigate` | `url: str`, `intent: str` |

Mobile adds `open_app(app_name)`, `list_apps()`, `long_press(y, x, seconds)`.

Three sharp disagreements with everyone else:

1. **Coordinates are normalised to a 1000x1000 space, integers 0-999** — "scale them from the
   normalized 1000x1000 coordinates". The client denormalises:
   `x_pixel = round(x / 1000 * screen_width)`.
2. **`y` is listed before `x`.**
3. **Every action carries an `intent: str`** — the model states what it is trying to achieve, in
   band, on every call.

Point 1 is the important one for a remote design: **Gemini's convention removes the screen-size
negotiation problem entirely.** The model never needs to know the target's resolution; the client
scales. The cost is that fine targets get quantised at high resolutions.

### 3.5 Anthropic's own Chrome MCP server — `computer` adapted for a remote target

The `claude-in-chrome` MCP server ships a `computer` tool that is recognisably the API tool with
remote-shaped changes. Its live schema (read from the running MCP server) differs from
`computer_20251124` as follows:

- **`tabId: number` is required on every call**, alongside `action`. A separate
  `tabs_context_mcp` tool exists to discover valid IDs — "If you don't have a valid tab ID, use
  tabs_context_mcp first to get available tabs."
- **`ref?: string`** — "Element reference ID from read_page or find tools (e.g. `ref_1`, `ref_2`).
  … Can be used as alternative to `coordinate` for click actions." A non-pixel addressing mode.
- **`modifiers?: string`** as its own field ("ctrl", "shift", "alt", "cmd"/"meta", "win", combinable
  with `+`) instead of overloading `text`.
- **`repeat?: number`** (1–100) for key actions, and `scroll_to` as an action.
- **`duration` is capped at 10 seconds** for `wait`.
- **`save_to_disk?: boolean`** on screenshot/zoom, returning a path — an out-of-band artefact
  channel.
- **No `display_width_px`/`display_height_px` in the tool definition at all.** Sizing moved to a
  separate imperative tool, `resize_window({ width, height, tabId })`.

That last point is the finding: when Anthropic themselves pointed `computer` at a target they did
not own the process of, they **dropped the compile-time display declaration and replaced it with a
runtime resize call, and added a required target selector.**

### 3.6 Playwright MCP — the no-coordinates convention

Source: `microsoft/playwright-mcp` README. Every interaction addresses an element, not a pixel:

```
browser_click:  element? (human-readable description, for permission prompts),
                target (exact element reference from the page snapshot, or a unique selector),
                doubleClick?, button?, modifiers?
browser_type:   element?, target, text, submit?, slowly?
browser_drag:   startElement?, startTarget, endElement?, endTarget
browser_press_key: key
browser_resize: width, height
browser_take_screenshot: element?, target?, type, filename?, fullPage?,
                scale ("css" | "device")
browser_snapshot: target?, filename?, depth?,
                boxes? ("Include each element's bounding box as [box=x,y,width,height] ...
                         Coordinates are viewport-relative, in CSS pixels")
```

Three transferable ideas: the **`element` + `target` pair** (a human-readable description used for
the permission prompt, plus a machine reference used for the action) turns every call into its own
audit record; **`scale: "css" | "device"`** names the DPR problem explicitly rather than hiding it in
a scale factor; and results can be redirected to a `filename` instead of returned inline.

### 3.7 MCP reference filesystem server

Source: `modelcontextprotocol/servers`, `src/filesystem/index.ts` (`secure-filesystem-server`).
Tools: `read_file`, `read_text_file`, `read_media_file`, `read_multiple_files`, `write_file`,
`edit_file`, `create_directory`, `list_directory`, `list_directory_with_sizes`, `directory_tree`,
`move_file`, `search_files`, `get_file_info`, `list_allowed_directories`.

```ts
const ReadTextFileArgsSchema = z.object({
  path: z.string(),
  tail: z.number().optional().describe('If provided, returns only the last N lines of the file'),
  head: z.number().optional().describe('If provided, returns only the first N lines of the file')
});

const WriteFileArgsSchema = z.object({ path: z.string(), content: z.string() });

const EditOperation = z.object({
  oldText: z.string().describe('Text to search for - must match exactly'),
  newText: z.string().describe('Text to replace with')
});
const EditFileArgsSchema = z.object({
  path: z.string(),
  edits: z.array(EditOperation),
  dryRun: z.boolean().default(false).describe('Preview changes using git-style diff format')
});

const SearchFilesArgsSchema = z.object({
  path: z.string(), pattern: z.string(),
  excludePatterns: z.array(z.string()).optional().default([])
});
const MoveFileArgsSchema = z.object({ source: z.string(), destination: z.string() });
```

Divergences from Claude Code worth noting: **`path` not `file_path`**; **`head`/`tail` instead of
`offset`/`limit`**; **`edits` is a batch** rather than one replacement per call; **`dryRun`** exists;
and `list_allowed_directories` is a **capability-discovery tool** — "Use this to understand which
directories and their nested paths are available before trying to access files." That last one is a
direct precedent for a remote tool advertising its own reachable namespace.

### 3.8 Where everyone agrees and disagrees

| Concept | Anthropic API tool | Claude Code / Managed Agents | OpenAI | MCP fs server |
| --- | --- | --- | --- | --- |
| Read a file | `view` + `path` + `view_range: [start, end]` | `read` / `file_path` + `offset` + `limit` (lines) | — (via shell / code interp.) | `read_text_file` + `path` + `head`/`tail` |
| Write a file | `create` + `path` + `file_text` | `write` / `file_path` + `content` | `apply_patch` `create_file` + `path` + `diff` | `write_file` + `path` + `content` |
| Edit a file | `str_replace` + `old_str`/`new_str` | `edit` / `old_string`/`new_string` + `replace_all` | `apply_patch` `update_file` + `diff` | `edit_file` + `edits[{oldText,newText}]` + `dryRun` |
| Find files | — | `glob` / `pattern` + `path?` | — | `search_files` + `path` + `pattern` + `excludePatterns` |
| Search contents | — | `grep` / `pattern` + rg-flag params | — | — |
| Run a command | `bash` / `command` + `restart?` | `bash` / `command` + `timeout` + `run_in_background` | `shell_command`/`exec_command` / `command`+`workdir`+`timeout_ms` | — |
| Insert at a line | `insert` + `insert_line` + `insert_text` | — | — | — |

**Agreed across all four:** a string-keyed dispatch on a path; exact-match string replacement as the
primary edit primitive; `content`/`file_text` as one whole string; text results as plain text.

**Contested, pick one and be explicit:** the path parameter's *name* (`path` vs `file_path`); the
edit strings' *names* (`old_str` vs `old_string` vs `oldText`); range addressing (`view_range` pair
vs `offset`+`limit` vs `head`/`tail`); one edit per call vs a batch; whether writes are whole-file or
diffs.

---

## 4. Computer use: the coordinate question, summarised

| | Anthropic `computer` | OpenAI `computer_use_preview` | Gemini `computer_use` | Playwright MCP |
| --- | --- | --- | --- | --- |
| Coordinate space | absolute px of the image sent | absolute px | **normalised 0–999** | none — element refs |
| Shape | `coordinate: [x, y]` | `x`, `y` flat | `y`, `x` flat (y first) | `target: string` |
| Who knows the screen size | caller declares it in the tool def | caller declares `display_width`/`display_height` | nobody needs to | caller sets it via `browser_resize` |
| Click buttons | separate actions (`left_click`, `right_click`, …) | one `click` + `button` enum | separate functions | `browser_click` + `button` |
| Modifiers | `text: "shift"` on the action | `keys: ["shift"]` | `key_down`/`key_up`/`hotkey` | `modifiers: []` |
| Scroll | `scroll_direction` + `scroll_amount` (ticks) | `scroll_x`/`scroll_y` (pixel delta) | `direction` + `magnitude_in_pixels` | — |
| Drag | `left_click_drag` + `start_coordinate` + `coordinate` | `drag` + `path: [{x,y}…]` | `drag_and_drop` + start/end pairs | `browser_drag` + start/end targets |
| Screenshot return | image block in `tool_result` | image | image | image or `filename` |
| Batching | one action per call | `actions` array supported | one per call | one per call |

For a remote tool that wants "no problems being used", the Anthropic shape is the one to copy
verbatim, because it is the shape the Claude models were trained against. The two decisions that
remain genuinely open are (a) whether to also accept OpenAI's flat `x`/`y` and `keys[]` spellings as
aliases, and (b) whether to adopt Gemini's normalised space as a *secondary* mode for targets whose
resolution the caller cannot fix in advance.

---

## 5. Statefulness in the surrounding protocols

- **The Claude Messages API is stateless.** "Nothing about your shell session travels between
  requests" — all continuity is the client's.
- **MCP Streamable HTTP** optionally assigns a session: "A server using the Streamable HTTP
  transport MAY assign a session ID at initialization time, by including it in an `Mcp-Session-Id`
  header". Clients must echo it on every subsequent request; a server that has terminated the
  session "MUST respond to requests containing that session ID with HTTP 404 Not Found", after which
  "the client MUST start a new session by sending a new `InitializeRequest` without a session ID".
  **This is the ready-made "the remote went away, reconnect" signal** for a toolbox provider spoken
  over MCP.
- **MCP roots** are the protocol's answer to "which paths are in scope": the client declares a
  `roots` capability, the server calls `roots/list` and receives
  `[{ "uri": "file:///home/user/projects/myproject", "name": "My Project" }]`, and the client emits
  `notifications/roots/list_changed` when the set changes. The spec says roots "MUST be a `file://`
  URI in the current specification" — **so MCP's own namespace primitive cannot today express a
  remote host either.**
- **E2B** (representative of the sandbox-provider category) addresses a remote box by opaque id:
  `Sandbox.create()` → `sandboxId`, `Sandbox.list({query:{state:['running']}})` to enumerate,
  `Sandbox.connect(sandboxId)` to re-attach after inactivity, then `sandbox.commands.run('ls -l')`.
  Note the shape: **create / list / connect / run** — the target is a first-class object with a
  lifecycle, not an implicit ambient.
- **Anthropic Managed Agents** put the container inside the session: one container per session, tool
  output over 100,000 characters spills to a file in that container, and vault credentials
  deliberately "never enter the sandbox" — they are injected by an Anthropic-side proxy *after* the
  request leaves it.

---

## 6. Where a REMOTE capability breaks these signatures

This is the section the remote-control design needs. Each item names the assumption, the evidence
that it is baked in, and what existing remote tooling does about it.

### 6.1 There is no target parameter, anywhere

`bash_20250124` takes `command` and `restart`. `str_replace_based_edit_tool` takes `command` and
`path`. `computer_20251124` takes `action` and `coordinate`. `read`/`write`/`edit`/`glob`/`grep`
take `file_path`/`pattern`/`path`. **Not one of them can say which machine.**

Worse, Anthropic's own docs record what happens when two execution environments coexist without a
selector — from the bash tool page:

> "If you're also using the Code execution tool, Claude has access to two separate execution
> environments: your local bash session and Anthropic's sandboxed container. State is not shared
> between them. See *Using code execution with other execution tools* for guidance on **prompting
> Claude to distinguish between environments**."

The mitigation is *prompting*. That is the failure mode to design out.

Three precedents for doing it properly, in increasing order of how much the model is told:

1. **OpenAI `shell_call.environment`** — a discriminated union on the call:
   `{"type":"local"}` | `{"type":"container_reference","container_id":"..."}`.
2. **Anthropic's Chrome MCP `tabId`** — a *required* target on every action, plus a separate
   discovery tool (`tabs_context_mcp`) and a tool description that tells the model to call discovery
   first.
3. **Codex `environment_id`** — optional (`"Omit to use the primary environment"`), sourced from an
   `<environment_context>` block injected into the conversation, with a developer-message preamble
   defining what an environment *is*, and a `wait_for_environment` tool for readiness.

Design consequence: a target selector belongs on **every** call, it should be **optional with a
declared default** (so single-target use reads exactly like the local signature the model knows),
and it needs a **companion discovery surface** — a list tool and/or a context block — because a
model cannot invent an opaque id.

### 6.2 Paths are unqualified and their absoluteness convention is contradictory

- Anthropic's editor tool: `path`, no absoluteness requirement stated, all examples relative
  (`primes.py`, `src/`, `utils/helpers.py`).
- Claude Code: `file_path`, "The absolute path to the file to write (**must be absolute, not
  relative**)".
- Codex: `workdir` per call, plus a description telling the model *"Always set the `workdir` param …
  Do not use `cd` unless absolutely necessary."*
- MCP roots: `file://` URIs only, per spec.

So a model arrives with two incompatible habits (relative-with-ambient-cwd, and
absolute-no-exceptions) and neither habit has a slot for authority. `file:///etc/hosts` names a
different file on every machine, and MCP's own root type cannot say which one.

Options, none free:
- **Target selector carries the authority; `path` stays a plain local-to-target absolute path.**
  Keeps the file-IO signature byte-identical to what models expect. Costs: a path pasted from one
  target's output can be silently applied to another; every result that echoes a path is ambiguous
  in the transcript.
- **Qualified paths** (`host:/abs/path`, or a real URI). Self-describing, greppable in a transcript,
  survives copy-paste between calls — but it is a *new* string format the model has never emitted,
  and every path-echoing output has to be rewritten in both directions.
- **A virtual root per target**, exactly as the memory tool does with `/memories`
  ("a prefix that your handler maps onto real storage"). `/@prod/etc/hosts`. Model-legible, no new
  parameter, and the mapping is the implementation's business. This is probably the strongest option
  precisely because there is prior art the models have seen.

Whichever is chosen, `list_allowed_directories` (MCP fs server) and `roots/list` (MCP spec) are the
precedents for **advertising** the namespace instead of making the model guess.

### 6.3 Working directory is ambient session state and remoteness makes that expensive

The bash tool's headline contract is that `cd /tmp` persists into the next call. Reproducing that
remotely means holding a live shell process per (target × session) on the far side, which turns
"remote control" into a stateful service with lifecycle, eviction and reconnection concerns.

The two escapes both exist in the wild:

- **Codex's escape:** kill the ambient. Add `workdir` to every call, default it to "the turn cwd",
  and *instruct the model in the tool description* not to use `cd`. Each call becomes independent
  and re-drivable after a reconnect.
- **Anthropic's escape:** keep the ambient but make resetting it explicit and cheap — `restart:
  true`, documented as "A restarted session starts clean: the working directory, environment
  variables, and any running processes are gone."

A remote tool almost certainly wants **both**: `workdir` per call for the common case, `restart` (or
an equivalent) for when the far-side session is wedged, and an honest error when the session the
model thinks it has no longer exists (MCP's HTTP 404 on a dead `Mcp-Session-Id` is the model to
copy).

### 6.4 Latency and timeouts have no home in the Anthropic signature

`bash_20250124` has **no timeout parameter at all** — "Your application owns everything else: the
shell process, the timeout, and the safety checks." Over a network that is untenable: the model
cannot express "this one is slow, wait longer", and it cannot distinguish *the command is still
running* from *the link died*.

There are two different clocks and the local signatures conflate them:

- how long the **command** may run, and
- how long the **call** may block before returning something.

Codex is the only surveyed design that separates them: `timeout_ms` ("Maximum command runtime") on
`shell_command`, versus `yield_time_ms` ("Wait before yielding output. Defaults to 10000 ms;
effective range is 250-30000 ms") on `exec_command`, which returns a `session_id` and *no*
`exit_code` if the command is still running, plus `wall_time_seconds` so the model knows what it
just spent. `write_stdin` with empty `chars` then polls — "Defaults to empty, which polls without
writing" — with a much longer allowed wait (5000–300000 ms).

Claude Code's compromise is different and simpler: `timeout?: number` in ms capped at 600000, plus
`run_in_background: boolean` and a separate `TaskOutput`/`TaskStop` pair keyed on `task_id`. A model
that has used Claude Code already knows this shape.

Also relevant: nothing streams. "No streaming: Output reaches Claude only when your application
returns the `tool_result` in the next request." A five-minute remote build produces exactly one
result block, at the end, or a timeout. Partial-yield (Codex) or background+poll (Claude Code) are
the only two shapes the model has ever been shown.

And output size is the caller's problem in every local design — "The API doesn't truncate tool
results (an oversized request is rejected)". Over a link, that becomes a transfer decision too.
Precedents for handling it honestly: Managed Agents spills >100,000 characters to a file and gives
the model the path; Codex returns `max_output_tokens` + `original_token_count`; Claude Code's
`GlobOutput.truncated` / `GrepOutput.appliedLimit` / `appliedOffset` report every truncation.

### 6.5 Session state: the read-before-edit ledger is the sharpest break

Claude Code's Edit refuses to act on a file it has not read this session, and refuses again if the
file changed since ("has been modified since read, either by the user or by a linter. Read it again
before attempting to write it"). That ledger lives **in the client**, keyed on local `stat` results.

Remotely, every part of that is wrong: the mtime is the far side's, clock skew is real, the file can
change between the read and the edit with a network round trip in between, and if the connection
drops the ledger and the far-side state desynchronise silently.

The mitigations that already exist in the surveyed tools:

- **Exact-match string replacement is itself an optimistic-concurrency check.** `str_replace` /
  `old_string` fails loudly when the file has drifted — Anthropic's docs devote error accordions to
  "Multiple matches for replacement" and "No matches for replacement". A remote edit that keeps
  exact-match semantics gets most of the safety without any ledger.
- **`dryRun`** (MCP fs server) — "Preview changes using git-style diff format" — lets the model
  verify before committing across a link.
- **`structuredPatch` + `originalFile`** in Claude Code's edit output means the caller can always
  reconstruct what was actually applied, which is what makes a retry after a dropped connection
  safe to reason about.

The design question to settle explicitly: **is the remote tool's edit idempotent under retry?** An
exact-match replacement is naturally near-idempotent (a second application fails to match). A
whole-file `write` is idempotent. `insert_line` and a `diff`-based `apply_patch` are not. That
argues for making string-replace the primary remote edit primitive and treating whole-file write as
the fallback — which happens to be exactly what the models expect anyway.

### 6.6 Screen size discovery does not exist, and the remote is the only one who knows it

`display_width_px` / `display_height_px` are **required fields of the tool definition** — fixed at
the moment the request is built, before any contact with the target. Anthropic's reference
implementation fills them from `WIDTH`/`HEIGHT` env vars set when the container starts. There is no
message in the protocol that asks a machine how big its screen is, and the failure mode when the
declaration is wrong is silent and systematic: "Clicks consistently offset in one direction —
`display_width_px`/`display_height_px` don't match the image dimensions actually sent."

For a remote target the size is (a) unknown until connection, (b) potentially different per target,
(c) mutable mid-session (the user resizes, plugs in a monitor, rotates a tablet), and (d)
complicated by device pixel ratio, which Playwright MCP is the only surveyed tool to name explicitly
(`scale: "css" | "device"`).

The four available answers, all with prior art:

1. **Declare-then-scale (Anthropic).** Discover the size at connect time via a side channel, declare
   it, and have the remote side letterbox/resize every screenshot to exactly those dimensions.
   Works, but the tool definition must be rebuilt whenever a target is added or a display changes —
   and changing the tool definition invalidates the prompt cache, since render order is
   `tools` → `system` → `messages`.
2. **Set-don't-ask (Chrome MCP / Playwright MCP).** Drop the declaration and expose
   `resize_window({width, height, tabId})` / `browser_resize({width, height})`. The agent *makes*
   the size what it wants. Only viable where the target is resizable.
3. **Normalised coordinates (Gemini).** 0–999 in both axes; the client denormalises. Size never
   needs to be known or negotiated. Cost: quantisation on large displays — one unit is ~4 px on a
   3840-wide screen.
4. **Report it in-band.** Return the current dimensions with every screenshot result and let the
   model use the numbers it was just given. No surveyed tool does this today, which is itself
   informative — but it composes with (1) and is the honest answer to "the size changed
   mid-session".

Whatever is chosen, one rule from the docs is non-negotiable: **the coordinates the model returns
are in the space of the image it was actually sent**, so whoever resizes owns the inverse mapping,
and the declared dimensions must equal the image dimensions exactly.

A remote wrinkle none of the local designs face: a screenshot is ~1,000–1,800 input tokens *and* now
also a network transfer. The prompt-cache advice (keep the last three screenshots, prune in batches
of 25 turns) becomes a bandwidth policy as well as a context policy.

### 6.7 Elevation

The map's remote-control entry calls for elevation (sudo/UAC/different account). The only surveyed
signature with a slot for it is OpenAI's older `local_shell`:

```python
user: Optional[str] = None   # Optional user to run the command as.
```

`bash_20250124` has nothing. Codex has `login: boolean` ("True runs with login shell semantics") and
a separate `request_permissions` tool, plus `sandbox_permissions` / `additional_permissions`
parameters generated by `create_approval_parameters`, but no user-switch. Managed Agents solve the
adjacent problem — credentials — by keeping them out of the sandbox entirely and injecting them at
an Anthropic-side proxy after the request leaves.

So elevation is genuinely unprecedented territory in model-facing tool signatures, and the nearest
prior art is `user: Optional[str]` plus a confirmation gate (Managed Agents' `always_ask` →
`tool_confirmation` with `tool_use_id`, or OpenAI's `pending_safety_checks: [{id, code, message}]`).

---

## 7. Concrete recommendations for the remote control design

1. **Copy Anthropic's client-tool signatures byte-for-byte for the single-target case.** Same names
   (`command`, `path`/`file_path`, `old_string`/`new_string`, `content`, `pattern`, `action`,
   `coordinate`, `text`, `scroll_direction`, `scroll_amount`), same semantics, same error strings
   where they are load-bearing (the `str_replace` non-match message is one the models recognise).
2. **Add exactly one new required-ish concept: the target.** Optional with a declared default so the
   single-target case is indistinguishable from local, plus a discovery tool
   (`list_allowed_directories` / `tabs_context_mcp` / `Sandbox.list` are all the same idea) and,
   optionally, an injected context block naming what is reachable (Codex's `<environment_context>`).
3. **Resolve the path-authority question explicitly and write it in the design doc.** The virtual-root
   option (`/@target/abs/path`, precedent: memory tool's `/memories`) is the one with the best
   chance of being used correctly without prompting.
4. **Separate the two clocks.** `timeout_ms` for the command, a yield/poll mechanism for the call.
   Prefer Claude Code's `run_in_background` + `task_id` shape over Codex's `yield_time_ms` if the
   audience is Claude models, since that is the shape they have used most.
5. **Report every truncation numerically** (`truncated`, `appliedLimit`, `original_token_count`), and
   spill genuinely large outputs to a file on the target with the path returned — both have prior art.
6. **Make edits exact-match string replacements** so retry-after-disconnect is safe, and return
   `structuredPatch` + `originalFile` so the caller can always tell what landed. Offer `dryRun`.
7. **Do not put display dimensions in the tool definition.** Either resize on connect and report the
   dimensions with every screenshot, or adopt normalised coordinates. Whichever: the declared size
   and the image size must be identical, and the size must be re-reportable mid-session.
8. **Surface liveness as a first-class error, not a timeout.** MCP's 404-on-dead-session is the
   pattern; Codex's `wait_for_environment` is the pattern for "not ready yet". A model that gets a
   distinguishable "the target is gone / starting / wedged" can recover; one that gets a generic
   timeout cannot.
9. **Budget the model-facing prose.** Codex caps a tool's description at 1,000 serialized bytes and
   discards oversized host-supplied text. The bash tool definition alone costs 325 input tokens on
   Opus 5. A capability tool with a target parameter, a discovery tool and elevation options will be
   tempted to explain itself at length; that cost is per-request and it sits in the cached prefix.

---

## Sources

Anthropic (fetched 2026-08-05, all as `.md`):
- <https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-reference.md>
- <https://platform.claude.com/docs/en/agents-and-tools/tool-use/bash-tool.md>
- <https://platform.claude.com/docs/en/agents-and-tools/tool-use/text-editor-tool.md>
- <https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool.md>
- <https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool.md>
- <https://platform.claude.com/docs/en/managed-agents/tools.md>
- <https://github.com/anthropics/anthropic-quickstarts/blob/main/computer-use-demo/computer_use_demo/tools/computer.py>
- `@anthropic-ai/claude-code` v2.1.63 — `sdk-tools.d.ts` (generated by json-schema-to-typescript from
  "JSON Schema definitions for Claude CLI tool inputs") and `cli.js` (error strings)
- `claude-in-chrome` MCP server — live tool schemas for `computer` and `resize_window`
- The `claude-api` skill (`SKILL.md`, `shared/tool-use-concepts.md`,
  `shared/managed-agents-tools.md`, `shared/live-sources.md`), used as the entry point and followed
  to the URLs above

OpenAI:
- `openai/openai-python` `src/openai/types/responses/` — `tool_param.py`, `computer_tool_param.py`,
  `computer_use_preview_tool_param.py`, `response_computer_tool_call.py`,
  `response_function_shell_tool_call.py`, `response_local_environment.py`,
  `response_container_reference.py`, `response_apply_patch_tool_call.py`, `response_output_item.py`
  (each "generated from our OpenAPI spec by Stainless")
- `openai/codex` — `codex-rs/core/src/tools/handlers/shell_spec.rs`,
  `codex-rs/core/src/tools/handlers/wait_for_environment.rs`,
  `codex-rs/core/src/context/environments_instructions.rs`

Google:
- <https://ai.google.dev/gemini-api/docs/computer-use>

Model Context Protocol:
- <https://modelcontextprotocol.io/specification/2025-06-18/client/roots.md>
- <https://modelcontextprotocol.io/specification/2025-06-18/basic/transports.md>
- `modelcontextprotocol/servers` — `src/filesystem/index.ts`
- `microsoft/playwright-mcp` — `README.md`

Sandbox providers:
- <https://e2b.mintlify.app/docs/commands.md>, <https://e2b.mintlify.app/docs/sandbox/connect.md>
