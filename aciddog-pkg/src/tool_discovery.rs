//! Runtime tool discovery: spawn a harness CLI in its non-interactive print
//! mode and extract the tools it actually has (including MCP-provided ones).
//! Claude reports its tool list deterministically in the `stream-json` init
//! event; every other harness is asked to enumerate its tools as a JSON
//! array, on a cheap model. Results are cached per harness in the data dir
//! and replace the static `pkg::tools` table wherever the catalog is read
//! (`effective_tools`); the static table remains the fallback.
//!
//! Discovery needs the harness to be logged in — failures are loud here and
//! best-effort at the install/update call sites.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::dirs::Dirs;
use crate::pkg::capability::HarnessId;

/// Hard per-harness budget: model start-up + one short completion.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(120);

const SCHEMA: u32 = 1;

/// The question for harnesses whose print mode carries no tool metadata.
/// Passed as a single argv element — never through a shell.
const ASK_PROMPT: &str = "List every tool available to you in this session, including MCP-provided tools. \
Do NOT call or use any tool while answering. \
Reply with ONLY a JSON array and nothing else - no markdown fences, no prose. \
Each element must be an object: {\"id\": \"<the exact tool identifier as it appears in your tool definitions>\", \"description\": \"<one short line>\"}.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredTool {
    pub id: String,
    #[serde(default)]
    pub description: String,
}

/// One cached discovery run, persisted at `data/tools/<harness>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryRecord {
    pub schema: u32,
    pub harness: String,
    pub discovered_at: String,
    pub harness_version: Option<String>,
    /// "init_event" (claude, deterministic) or "model_reply".
    pub method: String,
    /// Model the discovery ran on; None = the harness default.
    pub model: Option<String>,
    pub tools: Vec<DiscoveredTool>,
}

/// The merged catalog entry consumers see: discovered ids with labels and
/// descriptions backfilled from the static table.
#[derive(Debug, Clone, Serialize)]
pub struct ToolEntry {
    pub id: String,
    pub label: String,
    pub description: String,
}

fn cache_path(dirs: &Dirs, id: HarnessId) -> PathBuf {
    dirs.data.join("tools").join(format!("{}.json", id.name()))
}

/// Load the cached discovery for a harness. None on missing, corrupt,
/// schema-mismatched or empty records — read paths must never fail.
pub fn load(dirs: &Dirs, id: HarnessId) -> Option<DiscoveryRecord> {
    let bytes = std::fs::read(cache_path(dirs, id)).ok()?;
    let record: DiscoveryRecord = serde_json::from_slice(&bytes).ok()?;
    (record.schema == SCHEMA && !record.tools.is_empty()).then_some(record)
}

/// The catalog for one harness: the discovered list when a cache record
/// exists (labels/descriptions backfilled from the static table), else the
/// static table. Returns the entries plus the discovery timestamp.
pub fn effective_tools(dirs: &Dirs, id: HarnessId) -> (Vec<ToolEntry>, Option<String>) {
    match load(dirs, id) {
        Some(record) => {
            let entries = record
                .tools
                .iter()
                .map(|t| {
                    let stat = crate::pkg::tools::static_info(id, &t.id);
                    ToolEntry {
                        id: t.id.clone(),
                        label: stat.map(|s| s.label.to_string()).unwrap_or(t.id.clone()),
                        description: if !t.description.is_empty() {
                            t.description.clone()
                        } else {
                            stat.map(|s| s.description.to_string()).unwrap_or_default()
                        },
                    }
                })
                .collect();
            (entries, Some(record.discovered_at))
        }
        None => (
            crate::pkg::tools::tools(id)
                .iter()
                .map(|t| ToolEntry {
                    id: t.id.to_string(),
                    label: t.label.to_string(),
                    description: t.description.to_string(),
                })
                .collect(),
            None,
        ),
    }
}

/// The cheap model each harness's discovery runs on; config override wins.
/// None = let the harness use its default.
fn discover_model(id: HarnessId, config: &Config) -> Option<String> {
    if let Some(m) = config
        .harness
        .get(id.name())
        .and_then(|o| o.discover_model.clone())
    {
        return Some(m);
    }
    match id {
        HarnessId::Claude => Some("haiku".into()),
        HarnessId::Codex => Some("gpt-5.4-mini".into()),
        HarnessId::Copilot => Some("claude-haiku-4.5".into()),
        HarnessId::Opencode | HarnessId::Pi | HarnessId::Omp => None,
    }
}

/// Run discovery for one harness and persist the result. Never writes the
/// cache on failure, so a bad run cannot clobber a good earlier one.
pub fn discover(id: HarnessId, dirs: &Dirs, config: &Config) -> Result<DiscoveryRecord> {
    let bin = crate::harnesses::binary_path(id.name())
        .with_context(|| format!("{} binary not found on PATH", id.name()))?;
    let model = discover_model(id, config);

    // Parse/validation failures get one retry (models occasionally garble
    // the format); spawn failures don't (they won't improve).
    let tools = match run_once(id, &bin, model.as_deref(), dirs) {
        Ok(tools) => tools,
        Err(first) if first.downcast_ref::<ParseFailure>().is_some() => {
            eprintln!(
                "aciddog-pkg: warning: {} discovery reply unparsable ({first:#}); retrying once",
                id.name()
            );
            run_once(id, &bin, model.as_deref(), dirs)?
        }
        Err(e) => return Err(e),
    };

    let record = DiscoveryRecord {
        schema: SCHEMA,
        harness: id.name().to_string(),
        discovered_at: chrono::Utc::now().to_rfc3339(),
        harness_version: crate::harnesses::version_of(id.name()),
        method: if id == HarnessId::Claude {
            "init_event".into()
        } else {
            "model_reply".into()
        },
        model,
        tools,
    };
    let path = cache_path(dirs, id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&record)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(record)
}

/// Marker for "the harness ran but its output didn't parse" — the only
/// failure class worth retrying.
#[derive(Debug)]
struct ParseFailure(String);
impl std::fmt::Display for ParseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ParseFailure {}

fn run_once(
    id: HarnessId,
    bin: &std::path::Path,
    model: Option<&str>,
    dirs: &Dirs,
) -> Result<Vec<DiscoveredTool>> {
    let mut cmd = Command::new(bin);
    match id {
        // Claude's stream-json init event carries the exact tool list — no
        // model answer needed; the trivial prompt just ends the turn fast.
        HarnessId::Claude => {
            cmd.arg("-p").arg("Reply with just: ok");
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
            cmd.args(["--output-format", "stream-json", "--verbose"]);
        }
        HarnessId::Codex => {
            cmd.args(["exec", "--json", "--skip-git-repo-check"]);
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
            cmd.arg(ASK_PROMPT);
        }
        HarnessId::Copilot => {
            cmd.arg("-p").arg(ASK_PROMPT).arg("--silent");
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
        HarnessId::Opencode => {
            cmd.arg("run");
            if let Some(m) = model {
                cmd.args(["-m", m]);
            }
            cmd.arg(ASK_PROMPT);
        }
        HarnessId::Pi | HarnessId::Omp => {
            cmd.arg("-p").arg(ASK_PROMPT);
            if let Some(m) = model {
                cmd.args(["--model", m]);
            }
        }
    }
    // cwd = home keeps the session out of untrusted project dirs; the
    // harnesses live in ~/.local/bin, which headless spawners may lack.
    let path = std::env::var("PATH").unwrap_or_default();
    cmd.current_dir(&dirs.home)
        .env(
            "PATH",
            format!("{}:{path}", dirs.home.join(".local/bin").display()),
        )
        .stdin(Stdio::null()) // codex reads stdin otherwise
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = run_with_timeout(cmd, DISCOVER_TIMEOUT)
        .with_context(|| format!("failed to run {} for tool discovery", id.name()))?;
    let stdout = String::from_utf8_lossy(&output.0);
    if !output.2 {
        let stderr = String::from_utf8_lossy(&output.1);
        let tail: Vec<&str> = stderr
            .lines()
            .filter(|l| !l.trim().is_empty())
            .rev()
            .take(5)
            .collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        bail!(
            "{} exited with an error (is it logged in?): {}",
            id.name(),
            if tail.is_empty() {
                stdout.trim().lines().last().unwrap_or("(no output)")
            } else {
                Box::leak(tail.join(" | ").into_boxed_str())
            }
        );
    }

    let tools = match id {
        HarnessId::Claude => parse_claude_init(&stdout),
        HarnessId::Codex => parse_model_reply(&codex_reply_text(&stdout)),
        _ => parse_model_reply(&stdout),
    }
    .map_err(|msg| anyhow::Error::new(ParseFailure(msg)))?;
    Ok(tools)
}

/// Spawn-with-deadline without new dependencies: drain stdout/stderr on
/// threads, poll for exit, kill at the deadline. Returns (stdout, stderr,
/// success).
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(Vec<u8>, Vec<u8>, bool)> {
    let mut child = cmd.spawn()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok((
        stdout.join().unwrap_or_default(),
        stderr.join().unwrap_or_default(),
        status.success(),
    ))
}

/// Claude `--output-format stream-json`: find the init system event and take
/// its `tools` string array verbatim.
fn parse_claude_init(stdout: &str) -> std::result::Result<Vec<DiscoveredTool>, String> {
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] == "system" && v["subtype"] == "init" {
            let Some(names) = v["tools"].as_array() else {
                return Err("init event carried no tools array".into());
            };
            let mut out = Vec::new();
            for name in names {
                let Some(name) = name.as_str() else { continue };
                if valid_id(name) && !out.iter().any(|t: &DiscoveredTool| t.id == name) {
                    out.push(DiscoveredTool {
                        id: name.to_string(),
                        description: String::new(),
                    });
                }
            }
            if out.is_empty() {
                return Err("init event tools array was empty".into());
            }
            return Ok(out);
        }
    }
    Err("no init event in claude stream-json output".into())
}

/// Codex `exec --json`: the reply text lives in item.completed
/// agent_message events; concatenate them for the array extractor.
fn codex_reply_text(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] == "item.completed" && v["item"]["type"] == "agent_message" {
            if let Some(text) = v["item"]["text"].as_str() {
                out.push_str(text);
                out.push('\n');
            }
        }
    }
    out
}

/// Parse an ask-the-model reply: find the JSON array, accept `{id,
/// description}` objects or bare strings, validate every id (one bad element
/// rejects the whole reply — silently dropping would hide hallucinated
/// formats), dedupe preserving order.
fn parse_model_reply(text: &str) -> std::result::Result<Vec<DiscoveredTool>, String> {
    let Some(array) = extract_json_array(text) else {
        return Err(format!(
            "no JSON array in the reply (tail: {:?})",
            text.trim()
                .chars()
                .rev()
                .take(120)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        ));
    };
    let mut out: Vec<DiscoveredTool> = Vec::new();
    for item in array {
        let (id, description) = match &item {
            serde_json::Value::String(s) => (s.clone(), String::new()),
            serde_json::Value::Object(o) => (
                o.get("id")
                    .or_else(|| o.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                o.get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            ),
            other => return Err(format!("unexpected array element: {other}")),
        };
        if !valid_id(&id) {
            return Err(format!("invalid tool id {id:?}"));
        }
        if !out.iter().any(|t| t.id == id) {
            out.push(DiscoveredTool { id, description });
        }
    }
    if out.is_empty() {
        return Err("discovery returned no tools".into());
    }
    Ok(out)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Find the first balanced JSON array in free-form model output (fences,
/// prose, nested structures, brackets inside strings all tolerated).
fn extract_json_array(text: &str) -> Option<Vec<serde_json::Value>> {
    let text = strip_ansi(text);
    let bytes = text.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find('[') {
        let start = search_from + rel;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        for (i, &b) in bytes[start..].iter().enumerate() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                }
                continue;
            }
            match b {
                b'"' => in_string = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let slice = &text[start..start + i + 1];
                        if let Ok(serde_json::Value::Array(items)) = serde_json::from_str(slice) {
                            return Some(items);
                        }
                        break; // unbalanced/invalid: try the next '['
                    }
                }
                _ => {}
            }
        }
        search_from = start + 1;
    }
    None
}

/// Drop ANSI CSI/OSC sequences so escape-decorated output still parses.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                // CSI: parameters then a final byte in @..~
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC: terminated by BEL or ESC \
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {} // lone ESC: drop it
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_array() {
        let v = extract_json_array(r#"[{"id":"Bash","description":"x"}]"#).unwrap();
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn extracts_fenced_and_prose_wrapped() {
        let v = extract_json_array(
            "Here are my tools:\n```json\n[{\"id\":\"Read\"},{\"id\":\"Write\"}]\n```\nHope that helps!",
        )
        .unwrap();
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn handles_brackets_inside_strings_and_nesting() {
        let v = extract_json_array(
            r#"[{"id":"grep","description":"patterns like [a-z]{2} and \"quoted\""},{"id":"x","meta":{"a":[1,2]}}]"#,
        )
        .unwrap();
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn skips_unparsable_candidates() {
        // The first '[' starts a non-JSON bracket; the real array follows.
        let v = extract_json_array(r#"tools [see below]: ["a","b"]"#).unwrap();
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn strips_ansi_sequences() {
        let v = extract_json_array("\u{1b}[1m[\"Bash\"]\u{1b}[0m").unwrap();
        assert_eq!(v[0], "Bash");
    }

    #[test]
    fn garbage_is_none() {
        assert!(extract_json_array("no arrays here { }").is_none());
        assert!(extract_json_array("[unterminated").is_none());
    }

    #[test]
    fn model_reply_accepts_objects_and_bare_strings() {
        let tools =
            parse_model_reply(r#"["Bash", {"id":"Read","description":"read files"}, "Bash"]"#)
                .unwrap();
        assert_eq!(tools.len(), 2, "deduped");
        assert_eq!(tools[0].id, "Bash");
        assert_eq!(tools[1].description, "read files");
    }

    #[test]
    fn model_reply_rejects_bad_ids_wholesale() {
        assert!(parse_model_reply(r#"["ok", "has space"]"#).is_err());
        assert!(parse_model_reply(r#"["-flag"]"#).is_err());
        assert!(parse_model_reply("[]").is_err());
        assert!(parse_model_reply("no json").is_err());
    }

    #[test]
    fn claude_init_event_parses_between_junk_lines() {
        let out = "not json\n\
            {\"type\":\"system\",\"subtype\":\"hook_started\"}\n\
            {\"type\":\"system\",\"subtype\":\"init\",\"tools\":[\"Bash\",\"mcp__srv__tool\",\"Bash\"]}\n\
            {\"type\":\"result\"}\n";
        let tools = parse_claude_init(out).unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[1].id, "mcp__srv__tool");
        assert!(parse_claude_init("{\"type\":\"result\"}\n").is_err());
        assert!(
            parse_claude_init("{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[]}").is_err()
        );
    }

    #[test]
    fn codex_reply_text_concatenates_agent_messages() {
        let out = "{\"type\":\"turn.started\"}\n\
            {\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"[\\\"a\\\",\"}}\n\
            {\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"\\\"b\\\"]\"}}\n";
        let text = codex_reply_text(out);
        let tools = parse_model_reply(&text).unwrap();
        assert_eq!(tools.len(), 2);
    }

    fn tmp_dirs() -> (tempfile::TempDir, Dirs) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            home: tmp.path().join("home"),
            config: tmp.path().join("config"),
            cache: tmp.path().join("cache"),
            data: tmp.path().join("data"),
        };
        (tmp, dirs)
    }

    #[test]
    fn record_roundtrip_and_corrupt_load() {
        let (_tmp, dirs) = tmp_dirs();
        let record = DiscoveryRecord {
            schema: SCHEMA,
            harness: "claude".into(),
            discovered_at: "2026-07-15T00:00:00Z".into(),
            harness_version: None,
            method: "init_event".into(),
            model: Some("haiku".into()),
            tools: vec![DiscoveredTool {
                id: "Bash".into(),
                description: String::new(),
            }],
        };
        let path = cache_path(&dirs, HarnessId::Claude);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(load(&dirs, HarnessId::Claude).unwrap().tools[0].id, "Bash");
        assert!(load(&dirs, HarnessId::Codex).is_none(), "missing file");

        std::fs::write(&path, b"not json").unwrap();
        assert!(load(&dirs, HarnessId::Claude).is_none(), "corrupt file");
    }

    #[test]
    fn effective_tools_merges_and_falls_back() {
        let (_tmp, dirs) = tmp_dirs();
        // No cache: the static table, owned.
        let (static_list, at) = effective_tools(&dirs, HarnessId::Claude);
        assert!(at.is_none());
        assert!(static_list.iter().any(|t| t.id == "Bash"));

        // Cache present: replaces the static list; label/description
        // backfilled from the static entry when the id matches.
        let record = DiscoveryRecord {
            schema: SCHEMA,
            harness: "claude".into(),
            discovered_at: "2026-07-15T00:00:00Z".into(),
            harness_version: None,
            method: "init_event".into(),
            model: None,
            tools: vec![
                DiscoveredTool {
                    id: "Bash".into(),
                    description: String::new(),
                },
                DiscoveredTool {
                    id: "mcp__x__y".into(),
                    description: "from mcp".into(),
                },
            ],
        };
        let path = cache_path(&dirs, HarnessId::Claude);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let (merged, at) = effective_tools(&dirs, HarnessId::Claude);
        assert!(at.is_some());
        assert_eq!(merged.len(), 2, "replacement, not union");
        let bash = merged.iter().find(|t| t.id == "Bash").unwrap();
        assert!(
            !bash.description.is_empty(),
            "static description backfilled"
        );
        let mcp = merged.iter().find(|t| t.id == "mcp__x__y").unwrap();
        assert_eq!(mcp.label, "mcp__x__y", "unknown id: label = id");
        assert_eq!(mcp.description, "from mcp");
    }
}
