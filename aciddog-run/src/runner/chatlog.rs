//! Workspace-local, append-only chat transcripts. Native harness records are
//! normalized just enough for a common viewer and retained verbatim in `raw`.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub struct Start<'a> {
    pub harness: &'a str,
    pub cwd: &'a str,
    pub agent: Option<&'a str>,
    pub task: Option<&'a str>,
    pub pid: u32,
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
    let mut seen = HashSet::<String>::new();
    let exit_code = loop {
        ingest(
            &bundle,
            &meta,
            &mut out,
            &mut seq,
            &mut offsets,
            &mut copied,
            &mut seen,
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
        &mut seen,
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
    seen: &mut HashSet<String>,
) {
    for path in native_candidates(meta) {
        if !source_belongs(&path, meta) {
            continue;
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
            if !belongs_to_session(&raw, meta) {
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
    if meta.harness == "opencode" {
        ingest_opencode(bundle, meta, out, seq, copied, seen);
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
        "opencode" => &[],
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

fn source_belongs(path: &Path, meta: &Metadata) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut saw_cwd = false;
    for line in BufReader::new(file).lines().take(20).flatten() {
        let Ok(raw) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(cwd) = find_string(&raw, &["cwd", "directory", "workingDirectory"]) {
            saw_cwd = true;
            if Path::new(cwd) == Path::new(&meta.cwd) {
                return true;
            }
        }
    }
    !saw_cwd
}

fn ingest_opencode(
    bundle: &Path,
    meta: &Metadata,
    out: &mut File,
    seq: &mut u64,
    copied: &mut HashMap<PathBuf, String>,
    seen: &mut HashSet<String>,
) {
    let Some(home) = dirs::home_dir() else { return };
    let db = home.join(".local/share/opencode/opencode.db");
    if !db.is_file() {
        return;
    }
    let cwd = meta.cwd.replace('\'', "''");
    let query = format!(
        "SELECT 'message' AS record_type,m.id,m.time_created,m.data FROM message m JOIN session s ON s.id=m.session_id WHERE s.directory='{cwd}' AND s.time_created>={} UNION ALL SELECT 'part',p.id,p.time_created,p.data FROM part p JOIN session s ON s.id=p.session_id WHERE s.directory='{cwd}' AND s.time_created>={} ORDER BY time_created",
        meta.started_ms, meta.started_ms
    );
    let Ok(output) = std::process::Command::new("sqlite3")
        .args(["-json", db.to_string_lossy().as_ref(), &query])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let Ok(rows) = serde_json::from_slice::<Vec<Value>>(&output.stdout) else {
        return;
    };
    for row in rows {
        let key = format!(
            "{}:{}",
            row["record_type"].as_str().unwrap_or("event"),
            row["id"].as_str().unwrap_or("")
        );
        if !seen.insert(key) {
            continue;
        }
        let data = row["data"]
            .as_str()
            .and_then(|value| serde_json::from_str::<Value>(value).ok())
            .unwrap_or(Value::Null);
        let raw = json!({
            "type": format!("opencode.{}", row["record_type"].as_str().unwrap_or("event")),
            "id": row["id"], "time_created": row["time_created"], "data": data,
        });
        *seq += 1;
        let assets = capture_assets(bundle, &raw, copied);
        append(
            out,
            &json!({
                "record": "event", "seq": *seq, "at": event_time(&raw),
                "kind": event_kind(&raw), "role": event_role(&raw),
                "content": event_content(&raw), "source": db,
                "assets": assets, "raw": raw,
            }),
        );
    }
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

fn belongs_to_session(raw: &Value, meta: &Metadata) -> bool {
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
