//! Workspace-local, append-only chat transcripts. Native harness records are
//! normalized just enough for a common viewer and retained verbatim in `raw`.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Harnesses that announce their own session id (hooks for claude/codex, the
/// extension for pi/omp). Copilot has neither — its transcript filename is
/// the id, which the ingest loop bootstraps from a cwd match instead.
fn reports_session_id(harness: &str) -> bool {
    matches!(harness, "claude" | "codex" | "pi" | "omp")
}

pub struct Start<'a> {
    pub harness: &'a str,
    pub cwd: &'a str,
    pub agent: Option<&'a str>,
    pub task: Option<&'a str>,
    pub pid: u32,
    /// Filled with the harness's own session id when the capture identifies
    /// this session's native transcript. Only used for harnesses whose
    /// transcript filename IS the session id and which have no richer
    /// channel (copilot); hooks/extensions cover the rest.
    pub native_session: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

pub struct Capture {
    id: String,
    tx: mpsc::Sender<i32>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Capture {
    /// Logging is enabled only for workspace launches. The bridge supplies the
    /// workspace-owned root, keeping private harness transcripts out of global
    /// application state.
    pub fn start(start: Start<'_>) -> Option<Self> {
        let root = std::env::var_os("ACIDDOG_CHAT_LOG_DIR").filter(|v| !v.is_empty())?;
        let started_ms = now_ms();
        let id = format!("chat-{started_ms}-{}", start.pid);
        let bundle = PathBuf::from(root).join(&id);
        if let Err(error) = fs::create_dir_all(bundle.join("assets")) {
            tracing::warn!("could not create chat log bundle: {error}");
            return None;
        }
        let metadata = Metadata {
            id: id.clone(),
            harness: start.harness.to_owned(),
            cwd: start.cwd.to_owned(),
            agent: start.agent.map(str::to_owned),
            task: start.task.map(str::to_owned),
            pid: start.pid,
            started_ms,
            native_session: start.native_session,
        };
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || run_capture(bundle, metadata, rx));
        Some(Self {
            id,
            tx,
            handle: Some(handle),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn finish(mut self, exit_code: i32) {
        let _ = self.tx.send(exit_code);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct Metadata {
    id: String,
    harness: String,
    cwd: String,
    agent: Option<String>,
    task: Option<String>,
    pid: u32,
    started_ms: u128,
    native_session: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

fn run_capture(bundle: PathBuf, meta: Metadata, rx: mpsc::Receiver<i32>) {
    let transcript = bundle.join("session.aciddoglog");
    let Ok(mut out) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&transcript)
    else {
        return;
    };
    let mut seq = 0u64;
    append(
        &mut out,
        &json!({
            "record": "header", "format": "aciddog.chatlog", "version": 1,
            "id": meta.id, "harness": meta.harness, "cwd": meta.cwd,
            "agent": meta.agent, "task": meta.task, "pid": meta.pid,
            "started_at": iso_from_ms(meta.started_ms),
        }),
    );
    write_manifest(&bundle, &meta, "active", seq, None, None);

    let mut offsets = HashMap::<PathBuf, u64>::new();
    let mut copied = HashMap::<PathBuf, String>::new();
    let exit_code = loop {
        ingest(
            &bundle,
            &meta,
            &mut out,
            &mut seq,
            &mut offsets,
            &mut copied,
        );
        write_manifest(&bundle, &meta, "active", seq, None, None);
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(code) => break code,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break -1,
        }
    };
    // Native clients commonly flush their final assistant/tool records just
    // before exit. A short final drain catches them without delaying shutdown.
    thread::sleep(Duration::from_millis(250));
    ingest(
        &bundle,
        &meta,
        &mut out,
        &mut seq,
        &mut offsets,
        &mut copied,
    );
    let ended_ms = now_ms();
    append(
        &mut out,
        &json!({
            "record": "footer", "ended_at": iso_from_ms(ended_ms),
            "exit_code": exit_code, "events": seq,
        }),
    );
    let _ = out.flush();
    write_manifest(
        &bundle,
        &meta,
        "complete",
        seq,
        Some(exit_code),
        Some(ended_ms),
    );
}

fn ingest(
    bundle: &Path,
    meta: &Metadata,
    out: &mut File,
    seq: &mut u64,
    offsets: &mut HashMap<PathBuf, u64>,
    copied: &mut HashMap<PathBuf, String>,
) {
    // Every session in a workspace shares its cwd, so cwd alone cannot tell
    // two concurrent agents apart — attributing by cwd made each capture tail
    // every sibling's transcript and log all of them. Wait for the harness's
    // own session id instead; offsets stay untouched while we hold, so
    // nothing is lost when it lands.
    let native = meta.native_session.lock().ok().and_then(|id| id.clone());
    let native = native.as_deref();
    let candidates: Vec<PathBuf> = native_candidates(meta)
        .into_iter()
        .filter(|path| source_belongs(path, meta, native))
        .collect();
    // No id, no records — deliberately with no timeout and no "only one
    // candidate so it must be mine" shortcut. An idle agent has not created
    // its own transcript yet, so the sole candidate in the workspace is a
    // *sibling's* file; every relaxation of this rule ends with one agent's
    // conversation in another's log. The id arrives with the first hook, so
    // the only run that logs nothing is one with hooks switched off — which
    // has already given up agent state tracking for the same reason.
    if native.is_none() && reports_session_id(&meta.harness) {
        return;
    }
    for path in candidates {
        // Copilot has no hook/extension channel to announce its session id,
        // but its transcript filename IS the id (`session-state/<uuid>.jsonl`)
        // and this loop just proved the file belongs to this session.
        if meta.harness == "copilot"
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && let Ok(mut slot) = meta.native_session.lock()
            && slot.is_none()
        {
            *slot = Some(stem.to_string());
        }
        let offset = offsets.entry(path.clone()).or_default();
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            continue;
        };
        if len < *offset {
            *offset = 0;
        }
        if file.seek(SeekFrom::Start(*offset)).is_err() {
            continue;
        }
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let Ok(read) = reader.read_line(&mut line) else {
                break;
            };
            if read == 0 {
                break;
            }
            *offset += read as u64;
            let Ok(raw) = serde_json::from_str::<Value>(line.trim_end()) else {
                continue;
            };
            if !belongs_to_session(&raw, meta, native) {
                continue;
            }
            *seq += 1;
            let assets = capture_assets(bundle, &raw, copied);
            append(
                out,
                &json!({
                    "record": "event", "seq": *seq, "at": event_time(&raw),
                    "kind": event_kind(&raw), "role": event_role(&raw),
                    "content": event_content(&raw),
                    "source": path.display().to_string(), "assets": assets,
                    "raw": raw,
                }),
            );
        }
    }
    let _ = out.flush();
}

fn native_candidates(meta: &Metadata) -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return vec![];
    };
    let roots: &[PathBuf] = match meta.harness.as_str() {
        "claude" => &[home.join(".claude/projects")],
        "codex" => &[home.join(".codex/sessions")],
        "copilot" => &[home.join(".copilot/session-state")],
        "pi" => &[home.join(".pi/agent/sessions")],
        "omp" => &[home.join(".omp/agent/sessions")],
        _ => &[],
    };
    let mut found = Vec::new();
    for root in roots {
        collect_jsonl(root, meta.started_ms.saturating_sub(2_000), &mut found);
    }
    found.sort();
    found
}

/// Does this native transcript belong to our session? With the harness's own
/// session id known, that is an exact question — the file is named for it
/// (claude `<id>.jsonl`, pi/omp `<ts>_<id>.jsonl`, copilot `<id>/events.jsonl`)
/// or its records carry it. Without one we can only fall back to matching the
/// cwd, which every session in the workspace shares.
fn source_belongs(path: &Path, meta: &Metadata, native: Option<&str>) -> bool {
    fn name(value: Option<&std::ffi::OsStr>) -> Option<&str> {
        value.and_then(|s| s.to_str())
    }
    if let Some(id) = native {
        if name(path.file_stem()).is_some_and(|stem| stem_names_session(stem, id)) {
            return true;
        }
        // The parent directory stays an EXACT match. copilot needs it
        // (`<id>/events.jsonl`), but pi/omp name their sub-agent artefact
        // directory `<ts>_<id>` too — a suffix match here would pull every
        // sub-agent's conversation into the parent session's log.
        if name(path.parent().and_then(|p| p.file_name())) == Some(id) {
            return true;
        }
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut saw_cwd = false;
    for line in BufReader::new(file).lines().take(20).flatten() {
        let Ok(raw) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(id) = native
            && let Some(found) = record_session_id(&raw)
        {
            return found == id;
        }
        if let Some(cwd) = find_string(&raw, &["cwd", "directory", "workingDirectory"]) {
            saw_cwd = true;
            if Path::new(cwd) == Path::new(&meta.cwd) && native.is_none() {
                return true;
            }
        }
    }
    // A file that never names a session we could compare against is only ours
    // when we have nothing better to go on.
    native.is_none() && !saw_cwd
}

/// Is `stem` the transcript filename of session `id`? claude names the file for
/// the id outright; pi/omp prefix it with a timestamp (`<ts>_<id>`) and codex
/// with a kind and a timestamp (`rollout-<ts>-<id>`). The separator is required
/// — a bare `contains` would match one id inside a longer one.
fn stem_names_session(stem: &str, id: &str) -> bool {
    stem == id
        || stem
            .strip_suffix(id)
            .and_then(|prefix| prefix.chars().next_back())
            .is_some_and(|sep| sep == '_' || sep == '-')
}

fn session_id(raw: &Value) -> Option<&str> {
    find_string(raw, &["sessionId", "session_id"])
}

/// Session id as named by a record, including pi/omp's header record, which
/// puts it under the bare key `id` on `{"type":"session"}`. The broadened
/// lookup is gated on that type on purpose: on every other record `id` is a
/// message/tool-call id, and treating one as a session id would disown the
/// whole transcript.
fn record_session_id(raw: &Value) -> Option<&str> {
    session_id(raw).or_else(|| {
        (raw.get("type").and_then(Value::as_str) == Some("session"))
            .then(|| raw.get("id").and_then(Value::as_str))
            .flatten()
    })
}

fn collect_jsonl(dir: &Path, after_ms: u128, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl(&path, after_ms, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl")
            && entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .is_some_and(|d| d.as_millis() >= after_ms)
        {
            out.push(path);
        }
    }
}

fn belongs_to_session(raw: &Value, meta: &Metadata, native: Option<&str>) -> bool {
    // A record naming a session settles it outright — a sibling agent's
    // records can reach an accepted file (claude writes sub-agent turns with
    // their own id) and must not be folded into this transcript.
    if let (Some(id), Some(found)) = (native, record_session_id(raw)) {
        return found == id;
    }
    // Once a candidate is fresh, keep records lacking cwd (most continuation
    // records do). Explicitly different cwd values are rejected.
    let cwd = find_string(raw, &["cwd", "directory", "workingDirectory"]);
    cwd.is_none_or(|cwd| Path::new(cwd) == Path::new(&meta.cwd))
}

fn event_kind(raw: &Value) -> &'static str {
    let lower = raw.to_string().to_ascii_lowercase();
    if lower.contains("tool") || lower.contains("function_call") {
        "tool"
    } else if lower.contains("reason") || lower.contains("thinking") {
        "reasoning"
    } else if lower.contains("error") {
        "error"
    } else if lower.contains("system") || lower.contains("session") {
        "system"
    } else {
        "message"
    }
}

fn event_role(raw: &Value) -> Option<&str> {
    find_string(raw, &["role", "author"])
        .or_else(|| find_string(raw.get("message")?, &["role", "author"]))
        .or_else(|| find_string(raw.get("data")?, &["role", "author"]))
}

fn event_content(raw: &Value) -> Option<String> {
    for key in ["text", "content", "message", "summary", "name"] {
        if let Some(value) = raw.get(key) {
            if let Some(text) = value.as_str() {
                return Some(text.to_owned());
            }
            if let Some(text) = value.get("content").and_then(Value::as_str) {
                return Some(text.to_owned());
            }
        }
    }
    for key in ["payload", "data"] {
        if let Some(value) = raw.get(key)
            && let Some(content) = event_content(value)
        {
            return Some(content);
        }
    }
    None
}

fn event_time(raw: &Value) -> String {
    if let Some(value) = find_value(raw, &["timestamp", "created_at", "time", "time_created"]) {
        if let Some(text) = value.as_str() {
            return text.to_owned();
        }
        if let Some(number) = value.as_i64() {
            let millis = if number < 10_000_000_000 {
                number.saturating_mul(1_000)
            } else {
                number
            };
            if let Some(at) = chrono::DateTime::from_timestamp_millis(millis) {
                return at.to_rfc3339();
            }
        }
    }
    chrono::Utc::now().to_rfc3339()
}

fn find_value<'a>(raw: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| raw.get(*key))
        .or_else(|| raw.get("payload").and_then(|v| find_value(v, keys)))
        .or_else(|| raw.get("data").and_then(|v| find_value(v, keys)))
}

fn find_string<'a>(raw: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| raw.get(*key).and_then(Value::as_str))
        .or_else(|| raw.get("payload").and_then(|v| find_string(v, keys)))
        .or_else(|| raw.get("data").and_then(|v| find_string(v, keys)))
}

fn capture_assets(bundle: &Path, raw: &Value, copied: &mut HashMap<PathBuf, String>) -> Vec<Value> {
    let mut paths = Vec::new();
    find_paths(raw, &mut paths);
    paths
        .into_iter()
        .filter_map(|path| {
            let path = PathBuf::from(path);
            if !path.is_absolute() || !path.is_file() {
                return None;
            }
            if let Some(existing) = copied.get(&path) {
                return Some(json!({"source": path, "file": existing}));
            }
            let bytes = fs::read(&path).ok()?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            let ext = path.extension().and_then(|v| v.to_str()).unwrap_or("bin");
            let name = format!("{digest}.{ext}");
            fs::write(bundle.join("assets").join(&name), bytes).ok()?;
            copied.insert(path.clone(), name.clone());
            Some(json!({"source": path, "file": name}))
        })
        .collect()
}

fn find_paths<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(key.as_str(), "path" | "file_path" | "filepath")
                    && let Some(path) = value.as_str()
                {
                    out.push(path);
                }
                find_paths(value, out);
            }
        }
        Value::Array(values) => {
            for value in values {
                find_paths(value, out);
            }
        }
        _ => {}
    }
}

fn append(out: &mut File, value: &Value) {
    if serde_json::to_writer(&mut *out, value).is_ok() {
        let _ = out.write_all(b"\n");
    }
}

fn write_manifest(
    bundle: &Path,
    meta: &Metadata,
    status: &str,
    events: u64,
    exit_code: Option<i32>,
    ended_ms: Option<u128>,
) {
    let value = json!({
        "id": meta.id, "harness": meta.harness, "cwd": meta.cwd,
        "agent": meta.agent, "task": meta.task, "pid": meta.pid,
        "started_at": iso_from_ms(meta.started_ms),
        "ended_at": ended_ms.map(iso_from_ms), "status": status,
        "events": events, "exit_code": exit_code,
        // The harness session these records were scoped to; absent means the
        // capture never learned one and fell back to cwd attribution.
        "native_session": meta.native_session.lock().ok().and_then(|id| id.clone()),
    });
    let tmp = bundle.join("manifest.json.tmp");
    if fs::write(&tmp, serde_json::to_vec_pretty(&value).unwrap_or_default()).is_ok() {
        let _ = fs::rename(tmp, bundle.join("manifest.json"));
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn iso_from_ms(ms: u128) -> String {
    chrono::DateTime::from_timestamp_millis(ms.min(i64::MAX as u128) as i64)
        .unwrap_or_default()
        .to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(native: Option<&str>) -> Metadata {
        Metadata {
            id: "chat-1-2".into(),
            harness: "claude".into(),
            cwd: "/work/ws".into(),
            agent: None,
            task: None,
            pid: 2,
            started_ms: 0,
            native_session: std::sync::Arc::new(std::sync::Mutex::new(native.map(str::to_owned))),
        }
    }

    #[test]
    fn records_are_scoped_to_the_session_id_when_one_is_known() {
        let m = meta(Some("aaa"));
        let mine = json!({"sessionId": "aaa", "cwd": "/work/ws", "type": "user"});
        let sibling = json!({"sessionId": "bbb", "cwd": "/work/ws", "type": "user"});
        assert!(belongs_to_session(&mine, &m, Some("aaa")));
        // Same cwd, same file even — a sibling agent's turn is still not ours.
        assert!(!belongs_to_session(&sibling, &m, Some("aaa")));
        // Continuation records carrying neither id nor cwd stay.
        assert!(belongs_to_session(
            &json!({"type": "assistant"}),
            &m,
            Some("aaa")
        ));
    }

    #[test]
    fn without_a_session_id_attribution_falls_back_to_cwd() {
        let m = meta(None);
        assert!(belongs_to_session(&json!({"cwd": "/work/ws"}), &m, None));
        assert!(!belongs_to_session(&json!({"cwd": "/elsewhere"}), &m, None));
        // The id is ignored when we have none of our own to compare it to.
        assert!(belongs_to_session(
            &json!({"sessionId": "bbb", "cwd": "/work/ws"}),
            &m,
            None
        ));
    }

    #[test]
    fn transcript_files_are_matched_by_session_id_then_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let m = meta(Some("aaa"));
        let write = |name: &str, body: &str| {
            let p = dir.path().join(name);
            fs::write(&p, body).unwrap();
            p
        };
        // Claude names the file for the session, so the name alone settles it.
        let ours = write("aaa.jsonl", "{\"cwd\":\"/work/ws\"}\n");
        let theirs = write(
            "bbb.jsonl",
            "{\"sessionId\":\"bbb\",\"cwd\":\"/work/ws\"}\n",
        );
        assert!(source_belongs(&ours, &m, Some("aaa")));
        // Same workspace, different session: the old cwd-only rule took it.
        assert!(!source_belongs(&theirs, &m, Some("aaa")));
        assert!(source_belongs(&theirs, &meta(None), None));
    }

    /// pi/omp name the transcript `<ISO timestamp>_<uuid>.jsonl` and put the
    /// session id under `id` on a `{"type":"session"}` record — neither the
    /// exact-filename rule nor the `sessionId`/`session_id` lookup sees it.
    #[test]
    fn omp_transcripts_are_matched_by_the_id_suffix_and_the_session_record() {
        let dir = tempfile::tempdir().unwrap();
        let id = "019fac4f-21d2-7000-bb0f-cc0008899d9e";
        let other = "019f89a5-0b0f-7000-ba29-721e9d5448e2";
        let mut m = meta(Some(id));
        m.harness = "omp".into();
        let session = |id: &str| {
            format!(
                "{{\"type\":\"title\",\"v\":1,\"title\":\"x\"}}\n\
                 {{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\
                 \"cwd\":\"/work/ws\"}}\n"
            )
        };
        let write = |name: &str, body: &str| {
            let p = dir.path().join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
            p
        };
        let ours = write(
            &format!("2026-07-29T05-18-14-994Z_{id}.jsonl"),
            &session(id),
        );
        assert!(source_belongs(&ours, &m, Some(id)));
        // A sibling omp agent in the same workspace: same cwd, same directory,
        // and neither its name nor its session record is ours.
        let sibling = write(
            &format!("2026-07-29T05-25-00-000Z_{other}.jsonl"),
            &session(other),
        );
        assert!(!source_belongs(&sibling, &m, Some(id)));
        // Sub-agent transcripts live in `<ts>_<id>/<AgentName>.jsonl`. The
        // parent directory carries our id, but only as a suffix — relaxing the
        // directory rule would fold every sub-agent into this log.
        let subagent = write(
            &format!("2026-07-29T05-18-14-994Z_{id}/Sub.jsonl"),
            &session(other),
        );
        assert!(!source_belongs(&subagent, &m, Some(id)));
    }

    #[test]
    fn a_bare_id_key_is_only_a_session_id_on_a_session_record() {
        let m = meta(Some("aaa"));
        // omp's header names the session, so a foreign one is not ours...
        assert!(belongs_to_session(
            &json!({"type": "session", "id": "aaa", "cwd": "/work/ws"}),
            &m,
            Some("aaa")
        ));
        assert!(!belongs_to_session(
            &json!({"type": "session", "id": "bbb", "cwd": "/work/ws"}),
            &m,
            Some("aaa")
        ));
        // ...but on every other record `id` is a message id, and reading it as
        // a session id would disown the whole transcript.
        assert!(belongs_to_session(
            &json!({"type": "message", "id": "dd7d1b6b", "message": {"role": "assistant"}}),
            &m,
            Some("aaa")
        ));
    }

    #[test]
    fn an_id_is_only_a_filename_suffix_behind_a_separator() {
        assert!(stem_names_session("aaa", "aaa"));
        assert!(stem_names_session("2026-07-29T05-18-14-994Z_aaa", "aaa"));
        // codex: `rollout-<ts>-<id>.jsonl`.
        assert!(stem_names_session("rollout-2026-07-29T05-18-14-aaa", "aaa"));
        // A longer id merely ending in ours is a different session.
        assert!(!stem_names_session("xaaa", "aaa"));
        assert!(!stem_names_session("aaa_2026", "aaa"));
    }
}
