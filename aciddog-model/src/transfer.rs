//! Weight transfer to remote targets over the remote-control shell channel.
//! Remote-control has no file-transfer RPC and streaming gigabytes through a
//! PTY is not viable, so the target pulls each blob itself with `curl`
//! straight from the OCI registry, authenticated by a daemon-minted
//! Authorization header (short-lived pull-scoped Bearer token where the
//! registry has a token service; nothing at all for anonymous registries).
//!
//! The pipeline runs in ONE long-lived shell (variables persist between
//! `exec`s) and self-reports through single-line sentinels the daemon parses
//! from the merged PTY stream:
//!   AVAIL_KB:<n> USED_KB:<n> PREFLIGHT_OK TOKEN_OK SIZE:<hex>:<n>
//!   PROGRESS:<hex>:<n> CURL_EXIT:<hex>:<code> VERIFIED:<hex> CORRUPT:<hex>
//!   FINALIZED:<path> STEP_FAIL
//! Sentinels only count as full trimmed lines, so the PTY echo of the
//! commands themselves (which contains the sentinel text inline) never
//! matches.
//!
//! Secrets: the Authorization header value reaches the target via `read` on
//! the PTY with tty echo disabled — never argv (visible in `ps`). It is a
//! short-lived pull-scoped token whenever the registry offers one; only
//! Basic-only registries (no token service) see the credential itself.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::prelude::*;

use crate::exec::shell_quote;
use crate::model::{ModelFile, ResolvedModel};
use crate::rc::RemoteControl;

/// Max bytes of a single typed line; PTYs in canonical mode truncate at
/// 4096, so payloads are chunked well below that.
const MAX_LINE_PAYLOAD: usize = 2800;

pub trait ShellChannel: Send {
    fn exec(&mut self, command: &str) -> Result<()>;
    /// Send one raw input line (for `read` consumers); `\n` is appended.
    fn send_line(&mut self, data: &str) -> Result<()>;
    /// Newly-arrived merged PTY output since the last call.
    fn read_new(&mut self) -> Result<String>;
    fn close(&mut self);
}

/// ShellChannel over a remote-control interactive shell.
pub struct RcShell {
    rc: RemoteControl,
    token: String,
    shell: String,
    cursor: u64,
    closed: bool,
}

impl RcShell {
    pub fn open(rc: &RemoteControl, machine: &str) -> Result<Self> {
        let token = rc.session_issue(machine)?;
        let shell = rc.agent_call(
            &token,
            "shell.open",
            serde_json::json!({"machine": machine}),
        )?["shell"]["id"]
            .as_str()
            .context("shell.open returned no id")?
            .to_string();
        Ok(Self {
            rc: rc.clone(),
            token,
            shell,
            cursor: 0,
            closed: false,
        })
    }
}

impl ShellChannel for RcShell {
    fn exec(&mut self, command: &str) -> Result<()> {
        self.rc.agent_call(
            &self.token,
            "shell.exec",
            serde_json::json!({"shell": self.shell, "command": command}),
        )?;
        Ok(())
    }
    fn send_line(&mut self, data: &str) -> Result<()> {
        self.rc.agent_call(
            &self.token,
            "shell.send",
            serde_json::json!({
                "shell": self.shell,
                "data": BASE64_STANDARD.encode(format!("{data}\n")),
            }),
        )?;
        Ok(())
    }
    fn read_new(&mut self) -> Result<String> {
        let v = self.rc.agent_call(
            &self.token,
            "shell.read",
            serde_json::json!({"shell": self.shell, "cursor": self.cursor}),
        )?;
        let data = BASE64_STANDARD.decode(v["data"].as_str().unwrap_or(""))?;
        self.cursor = v["cursor"].as_u64().unwrap_or(self.cursor);
        if v["shell"]["exited"].as_bool().unwrap_or(false) {
            self.closed = true;
            bail!("target shell exited unexpectedly")
        }
        Ok(String::from_utf8_lossy(&data).into_owned())
    }
    fn close(&mut self) {
        if !self.closed {
            let _ = self.rc.agent_call(
                &self.token,
                "shell.close",
                serde_json::json!({"shell": self.shell}),
            );
        }
        self.rc.session_revoke(&self.token);
        self.closed = true;
    }
}

/// Everything needed to land one resolved model on one target.
pub struct TransferPlan {
    /// Target-side model root (`model_dir`).
    pub base_dir: String,
    /// Final dir name under base_dir: `<model>@sha256-<12hex>`.
    pub dest_name: String,
    pub resolved: ResolvedModel,
    /// Registry blob URL prefix (`Reference::blob_url_base()`) — blobs are
    /// fetched from `<base>/<digest>`.
    pub blob_url_base: String,
}

impl TransferPlan {
    fn blob_url(&self, digest: &str) -> String {
        format!("{}/{digest}", self.blob_url_base.trim_end_matches('/'))
    }
}

#[derive(Debug)]
pub struct TransferOutcome {
    /// Absolute final model dir on the target.
    pub dest_dir: String,
}

pub struct ShellTransfer {
    pub poll_interval: Duration,
    pub step_timeout: Duration,
    /// No download progress for this long → retryable failure.
    pub stall_timeout: Duration,
}

impl Default for ShellTransfer {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(500),
            step_timeout: Duration::from_secs(120),
            stall_timeout: Duration::from_secs(600),
        }
    }
}

/// Line-buffered sentinel scanner over chunked PTY reads.
struct LineScanner {
    pending: String,
}

impl LineScanner {
    fn new() -> Self {
        Self {
            pending: String::new(),
        }
    }
    fn push(&mut self, chunk: &str) -> Vec<String> {
        self.pending.push_str(chunk);
        let mut lines = Vec::new();
        while let Some(pos) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=pos).collect();
            // PTY escapes (e.g. bash's bracketed-paste toggle) glue onto
            // output lines and would hide sentinels.
            let clean = crate::exec::strip_ansi(&line);
            lines.push(clean.trim_end_matches(['\n', '\r']).trim().to_string());
        }
        lines
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sentinel {
    AvailKb(u64),
    UsedKb(u64),
    PreflightOk,
    TokenOk,
    Size(String, u64),
    Progress(String, u64),
    CurlExit(String, i64),
    Verified(String),
    Corrupt(String),
    Finalized(String),
    StepFail,
}

/// Full-line sentinel parse; anything else (echo, prompts, noise) is None.
pub fn parse_sentinel(line: &str) -> Option<Sentinel> {
    if line == "PREFLIGHT_OK" {
        return Some(Sentinel::PreflightOk);
    }
    if line == "TOKEN_OK" {
        return Some(Sentinel::TokenOk);
    }
    if line == "STEP_FAIL" {
        return Some(Sentinel::StepFail);
    }
    let hex_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(rest) = line.strip_prefix("AVAIL_KB:") {
        return rest.parse().ok().map(Sentinel::AvailKb);
    }
    if let Some(rest) = line.strip_prefix("USED_KB:") {
        return rest.parse().ok().map(Sentinel::UsedKb);
    }
    if let Some(rest) = line.strip_prefix("FINALIZED:") {
        if rest.starts_with('/') {
            return Some(Sentinel::Finalized(rest.to_string()));
        }
        return None;
    }
    for (prefix, build) in [
        ("SIZE:", 0),
        ("PROGRESS:", 1),
        ("CURL_EXIT:", 2),
        ("VERIFIED:", 3),
        ("CORRUPT:", 4),
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return match build {
                3 | 4 => {
                    if !hex_ok(rest) {
                        return None;
                    }
                    Some(if build == 3 {
                        Sentinel::Verified(rest.into())
                    } else {
                        Sentinel::Corrupt(rest.into())
                    })
                }
                _ => {
                    let (hex, value) = rest.split_once(':')?;
                    if !hex_ok(hex) {
                        return None;
                    }
                    match build {
                        0 => value.parse().ok().map(|v| Sentinel::Size(hex.into(), v)),
                        1 => value
                            .parse()
                            .ok()
                            .map(|v| Sentinel::Progress(hex.into(), v)),
                        _ => value
                            .parse()
                            .ok()
                            .map(|v| Sentinel::CurlExit(hex.into(), v)),
                    }
                }
            };
        }
    }
    None
}

impl ShellTransfer {
    /// Run the full pipeline. `auth_header` is the full `Authorization`
    /// value for registry blob fetches (None for anonymous registries);
    /// `progress` receives cumulative bytes present on the target; `cancel`
    /// is polled between reads.
    pub fn run(
        &self,
        shell: &mut dyn ShellChannel,
        plan: &TransferPlan,
        auth_header: Option<&str>,
        progress: &(dyn Fn(u64) + Send + Sync),
        cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<TransferOutcome> {
        let mut scanner = LineScanner::new();
        let result = self.run_inner(shell, plan, auth_header, progress, cancel, &mut scanner);
        shell.close();
        result
    }

    fn run_inner(
        &self,
        shell: &mut dyn ShellChannel,
        plan: &TransferPlan,
        auth_header: Option<&str>,
        progress: &(dyn Fn(u64) + Send + Sync),
        cancel: &(dyn Fn() -> bool + Send + Sync),
        scanner: &mut LineScanner,
    ) -> Result<TransferOutcome> {
        let base = shell_quote(&plan.base_dir);
        let dest = shell_quote(&plan.dest_name);
        // Step 1: dirs + disk preflight. The .tmp dir is keyed by dest name
        // (which embeds the manifest digest) so retries resume partials.
        shell.exec(&format!(
            "BASE={base}; DEST={dest}; TMP=\"$BASE/.tmp/$DEST\"; \
             mkdir -p \"$TMP\" && cd \"$TMP\" && \
             set -- $(df -Pk \"$BASE\" | tail -1) && echo \"AVAIL_KB:$4\" && \
             set -- $(du -sk \"$TMP\") && echo \"USED_KB:$1\" && \
             echo PREFLIGHT_OK || echo STEP_FAIL"
        ))?;
        let mut avail_kb = 0u64;
        let mut used_kb = 0u64;
        self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
            Sentinel::AvailKb(n) => {
                avail_kb = *n;
                None
            }
            Sentinel::UsedKb(n) => {
                used_kb = *n;
                None
            }
            Sentinel::PreflightOk => Some(Ok(())),
            Sentinel::StepFail => Some(Err(anyhow::anyhow!("target preflight failed"))),
            _ => None,
        })?;
        let remaining = plan.resolved.total_bytes.saturating_sub(used_kb * 1024);
        let margin = 512 * 1024 * 1024;
        if avail_kb * 1024 < remaining + margin {
            bail!(
                "target is short on disk: {} MiB free, {} MiB needed (plus 512 MiB margin)",
                avail_kb / 1024,
                remaining / (1024 * 1024) + 512
            )
        }
        // Step 2: curl config. When the registry needs auth, `read` takes
        // the Authorization value from the PTY with echo off; printf is a
        // builtin so it never appears in argv.
        match auth_header {
            Some(header) => {
                shell.exec(
                    "umask 077; stty -echo 2>/dev/null; IFS= read -r T; stty echo 2>/dev/null; \
                     printf 'header = \"Authorization: %s\"\\nretry = 5\\nfail\\nlocation\\nsilent\\nshow-error\\n' \"$T\" > curl.cfg; \
                     unset T; echo TOKEN_OK",
                )?;
                shell.send_line(header)?;
            }
            None => {
                shell.exec(
                    "umask 077; printf 'retry = 5\\nfail\\nlocation\\nsilent\\nshow-error\\n' > curl.cfg && \
                     echo TOKEN_OK || echo STEP_FAIL",
                )?;
            }
        }
        self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
            Sentinel::TokenOk => Some(Ok(())),
            Sentinel::StepFail => Some(Err(anyhow::anyhow!("curl config install failed"))),
            _ => None,
        })?;
        // Step 3: files, sequentially.
        let mut done_base = 0u64;
        for file in &plan.resolved.files {
            self.fetch_one(shell, scanner, plan, file, done_base, progress, cancel)?;
            done_base += file.size;
            progress(done_base);
        }
        // Step 4: finalize — rename to real filenames, write the marker,
        // atomic dir swap into place.
        let marker = serde_json::json!({
            "manifest_digest": plan.resolved.manifest_digest,
            "reference": plan.resolved.reference,
            "files": plan.resolved.files.iter().map(|f| serde_json::json!({
                "filename": f.filename, "digest": f.digest, "size": f.size,
            })).collect::<Vec<_>>(),
        });
        self.write_target_file(
            shell,
            scanner,
            cancel,
            ".aciddog-model.json",
            format!("{marker}\n").as_bytes(),
        )?;
        let mut moves = Vec::new();
        for file in &plan.resolved.files {
            let hex = short_hex(&file.digest);
            if let Some(parent) = std::path::Path::new(&file.filename).parent()
                && !parent.as_os_str().is_empty()
            {
                moves.push(format!(
                    "mkdir -p {}",
                    shell_quote(&parent.display().to_string())
                ));
            }
            moves.push(format!("mv \"f.{hex}\" {}", shell_quote(&file.filename)));
        }
        shell.exec(&format!(
            "{} && rm -f curl.cfg curl.err f.*.ok && \
             rm -rf \"$BASE/$DEST\" && mv \"$TMP\" \"$BASE/$DEST\" && \
             echo \"FINALIZED:$BASE/$DEST\" || echo STEP_FAIL",
            moves.join(" && ")
        ))?;
        let mut dest_dir = String::new();
        self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
            Sentinel::Finalized(path) => {
                dest_dir = path.clone();
                Some(Ok(()))
            }
            Sentinel::StepFail => Some(Err(anyhow::anyhow!("target finalize failed"))),
            _ => None,
        })?;
        Ok(TransferOutcome { dest_dir })
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_one(
        &self,
        shell: &mut dyn ShellChannel,
        scanner: &mut LineScanner,
        plan: &TransferPlan,
        file: &ModelFile,
        done_base: u64,
        progress: &(dyn Fn(u64) + Send + Sync),
        cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<()> {
        let hex = short_hex(&file.digest);
        let full_hex = file.digest.trim_start_matches("sha256:");
        for attempt in 0..3 {
            // Verified on a previous run/attempt?
            shell.exec(&format!(
                "test -f \"f.{hex}.ok\" && echo \"VERIFIED:{hex}\" || \
                 echo \"SIZE:{hex}:$(stat -c %s \"f.{hex}\" 2>/dev/null || echo 0)\""
            ))?;
            let mut current = 0u64;
            let mut verified = false;
            self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
                Sentinel::Verified(h) if h == &hex => {
                    verified = true;
                    Some(Ok(()))
                }
                Sentinel::Size(h, n) if h == &hex => {
                    current = *n;
                    Some(Ok(()))
                }
                _ => None,
            })?;
            if verified {
                return Ok(());
            }
            if current > file.size {
                shell.exec(&format!("rm -f \"f.{hex}\"; echo \"SIZE:{hex}:0\""))?;
                self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
                    Sentinel::Size(h, _) if h == &hex => Some(Ok(())),
                    _ => None,
                })?;
                current = 0;
            }
            if current < file.size {
                // Download with resume; a sidecar loop stats the file every
                // 2s so the daemon can observe progress through the PTY.
                let url = shell_quote(&plan.blob_url(&file.digest));
                shell.exec(&format!(
                    "( curl -K curl.cfg -C - -o \"f.{hex}\" {url} >curl.err 2>&1 & C=$!; \
                     while kill -0 $C 2>/dev/null; do \
                       echo \"PROGRESS:{hex}:$(stat -c %s \"f.{hex}\" 2>/dev/null || echo 0)\"; sleep 2; \
                     done; wait $C; EC=$?; echo \"CURL_EXIT:{hex}:$EC\" )"
                ))?;
                let mut exit_code = None;
                let mut last_bytes = current;
                let mut last_change = Instant::now();
                loop {
                    if cancel() {
                        bail!("transfer canceled")
                    }
                    let chunk = shell.read_new()?;
                    for line in scanner.push(&chunk) {
                        match parse_sentinel(&line) {
                            Some(Sentinel::Progress(h, n)) if h == hex => {
                                if n > last_bytes {
                                    last_bytes = n;
                                    last_change = Instant::now();
                                }
                                progress(done_base + n.min(file.size));
                            }
                            Some(Sentinel::CurlExit(h, code)) if h == hex => {
                                exit_code = Some(code);
                            }
                            _ => {}
                        }
                    }
                    if let Some(code) = exit_code {
                        if code != 0 {
                            let log = self.read_error_log(shell, scanner, cancel);
                            if attempt == 2 {
                                bail!("curl failed (exit {code}) fetching {}: {log}", file.digest)
                            }
                            tracing::warn!(digest=%file.digest, "curl exit {code} (attempt {attempt}): {log}");
                        }
                        break;
                    }
                    if last_change.elapsed() > self.stall_timeout {
                        bail!(
                            "transfer of {} stalled for {:?} at {} bytes",
                            file.digest,
                            self.stall_timeout,
                            last_bytes
                        )
                    }
                    std::thread::sleep(self.poll_interval);
                }
                if exit_code != Some(0) {
                    continue; // retry attempt
                }
            }
            // Verify. sha256sum over huge files is slow — scale the timeout.
            let verify_timeout = Duration::from_secs(60 + file.size / (50 * 1024 * 1024));
            shell.exec(&format!(
                "echo \"{full_hex}  f.{hex}\" | sha256sum -c - >/dev/null 2>&1 && \
                 {{ touch \"f.{hex}.ok\"; echo \"VERIFIED:{hex}\"; }} || \
                 {{ rm -f \"f.{hex}\"; echo \"CORRUPT:{hex}\"; }}"
            ))?;
            let mut ok = false;
            self.wait(shell, scanner, cancel, verify_timeout, |s| match s {
                Sentinel::Verified(h) if h == &hex => {
                    ok = true;
                    Some(Ok(()))
                }
                Sentinel::Corrupt(h) if h == &hex => Some(Ok(())),
                _ => None,
            })?;
            if ok {
                return Ok(());
            }
            tracing::warn!(digest=%file.digest, "blob corrupt on target (attempt {attempt}); re-downloading");
        }
        bail!("blob {} failed verification after 3 attempts", file.digest)
    }

    /// Best-effort tail of curl's error log after a failed download.
    fn read_error_log(
        &self,
        shell: &mut dyn ShellChannel,
        scanner: &mut LineScanner,
        cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> String {
        if shell
            .exec("tail -c 300 curl.err 2>/dev/null; echo; echo TOKEN_OK")
            .is_err()
        {
            return String::new();
        }
        let mut lines: Vec<String> = Vec::new();
        let deadline = Instant::now() + self.step_timeout;
        'outer: loop {
            if cancel() || Instant::now() >= deadline {
                break;
            }
            let Ok(chunk) = shell.read_new() else { break };
            for line in scanner.push(&chunk) {
                match parse_sentinel(&line) {
                    Some(Sentinel::TokenOk) => break 'outer,
                    Some(_) => {}
                    // Skip the echo of the tail command itself.
                    None if line.contains("TOKEN_OK") => {}
                    None if !line.is_empty() => lines.push(line),
                    None => {}
                }
            }
            std::thread::sleep(self.poll_interval);
        }
        lines.join(" | ").chars().take(300).collect()
    }

    /// Write small file contents on the target via base64 chunks (canonical
    /// PTYs truncate long input lines, so payloads stay short).
    fn write_target_file(
        &self,
        shell: &mut dyn ShellChannel,
        scanner: &mut LineScanner,
        cancel: &(dyn Fn() -> bool + Send + Sync),
        name: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let b64 = BASE64_STANDARD.encode(bytes);
        let name = shell_quote(name);
        shell.exec(&format!(
            ": > {name}.b64 && echo TOKEN_OK || echo STEP_FAIL"
        ))?;
        self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
            Sentinel::TokenOk => Some(Ok(())),
            Sentinel::StepFail => Some(Err(anyhow::anyhow!("marker write failed"))),
            _ => None,
        })?;
        for chunk in b64.as_bytes().chunks(MAX_LINE_PAYLOAD) {
            shell.exec(&format!(
                "printf '%s' '{}' >> {name}.b64 && echo TOKEN_OK || echo STEP_FAIL",
                std::str::from_utf8(chunk).unwrap()
            ))?;
            self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
                Sentinel::TokenOk => Some(Ok(())),
                Sentinel::StepFail => Some(Err(anyhow::anyhow!("marker write failed"))),
                _ => None,
            })?;
        }
        shell.exec(&format!(
            "base64 -d < {name}.b64 > {name} && rm -f {name}.b64 && echo TOKEN_OK || echo STEP_FAIL"
        ))?;
        self.wait(shell, scanner, cancel, self.step_timeout, |s| match s {
            Sentinel::TokenOk => Some(Ok(())),
            Sentinel::StepFail => Some(Err(anyhow::anyhow!("marker write failed"))),
            _ => None,
        })
    }

    fn wait(
        &self,
        shell: &mut dyn ShellChannel,
        scanner: &mut LineScanner,
        cancel: &(dyn Fn() -> bool + Send + Sync),
        timeout: Duration,
        mut visit: impl FnMut(&Sentinel) -> Option<Result<()>>,
    ) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel() {
                bail!("transfer canceled")
            }
            let chunk = shell.read_new()?;
            for line in scanner.push(&chunk) {
                if let Some(sentinel) = parse_sentinel(&line)
                    && let Some(result) = visit(&sentinel)
                {
                    return result;
                }
            }
            if Instant::now() >= deadline {
                bail!("target step timed out after {timeout:?}")
            }
            std::thread::sleep(self.poll_interval);
        }
    }
}

fn short_hex(digest: &str) -> String {
    let hex = digest.trim_start_matches("sha256:");
    hex[..12.min(hex.len())].to_string()
}

/// Final on-target dir name for a resolved model.
pub fn dest_name(model_name: &str, manifest_digest: &str) -> String {
    format!("{model_name}@sha256-{}", short_hex(manifest_digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ResolvedModel;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[test]
    fn sentinels_parse_and_reject_echo() {
        assert_eq!(parse_sentinel("PREFLIGHT_OK"), Some(Sentinel::PreflightOk));
        assert_eq!(
            parse_sentinel("AVAIL_KB:1024"),
            Some(Sentinel::AvailKb(1024))
        );
        assert_eq!(
            parse_sentinel("PROGRESS:abc123:999"),
            Some(Sentinel::Progress("abc123".into(), 999))
        );
        assert_eq!(
            parse_sentinel("CURL_EXIT:abc123:0"),
            Some(Sentinel::CurlExit("abc123".into(), 0))
        );
        assert_eq!(
            parse_sentinel("FINALIZED:/models/x@sha256-ab"),
            Some(Sentinel::Finalized("/models/x@sha256-ab".into()))
        );
        // Echoed commands contain sentinel text inline but never as the
        // whole line — and $(...) placeholders must not parse.
        assert_eq!(
            parse_sentinel("( curl ... ; echo \"PROGRESS:abc:$(stat -c %s f)\" )"),
            None
        );
        assert_eq!(parse_sentinel("PROGRESS:abc:$(stat"), None);
        assert_eq!(parse_sentinel("echo PREFLIGHT_OK || echo STEP_FAIL"), None);
        assert_eq!(parse_sentinel("VERIFIED:not-hex!"), None);
    }

    #[test]
    fn line_scanner_handles_split_lines() {
        let mut s = LineScanner::new();
        assert!(s.push("PROG").is_empty());
        let lines = s.push("RESS:aa:1\r\nPREFLIGHT_OK\nleft");
        assert_eq!(lines, vec!["PROGRESS:aa:1", "PREFLIGHT_OK"]);
        assert_eq!(s.push("over\n"), vec!["leftover"]);
    }

    /// A real `sh` behind pipes: commands go to stdin, merged output comes
    /// back. Exercises the actual pipeline scripts end to end (curl fetches
    /// from file:// URLs so no server is needed).
    struct LocalShell {
        child: std::process::Child,
        stdin: std::process::ChildStdin,
        buffer: Arc<Mutex<Vec<u8>>>,
        read_at: usize,
    }

    impl LocalShell {
        fn spawn() -> Self {
            let mut child = std::process::Command::new("sh")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let stdin = child.stdin.take().unwrap();
            let buffer: Arc<Mutex<Vec<u8>>> = Arc::default();
            for mut pipe in [
                Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
                Box::new(child.stderr.take().unwrap()),
            ] {
                let buffer = buffer.clone();
                std::thread::spawn(move || {
                    let mut chunk = [0u8; 4096];
                    while let Ok(n) = pipe.read(&mut chunk) {
                        if n == 0 {
                            break;
                        }
                        buffer.lock().unwrap().extend_from_slice(&chunk[..n]);
                    }
                });
            }
            Self {
                child,
                stdin,
                buffer,
                read_at: 0,
            }
        }
    }

    impl ShellChannel for LocalShell {
        fn exec(&mut self, command: &str) -> Result<()> {
            writeln!(self.stdin, "{command}")?;
            Ok(())
        }
        fn send_line(&mut self, data: &str) -> Result<()> {
            writeln!(self.stdin, "{data}")?;
            Ok(())
        }
        fn read_new(&mut self) -> Result<String> {
            let buffer = self.buffer.lock().unwrap();
            let chunk = String::from_utf8_lossy(&buffer[self.read_at..]).into_owned();
            self.read_at = buffer.len();
            Ok(chunk)
        }
        fn close(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn sha256_hex(data: &[u8]) -> String {
        use sha2::Digest;
        crate::token::hex_encode(&sha2::Sha256::digest(data))
    }

    #[test]
    fn full_pipeline_against_local_sh_and_file_urls() {
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: curl not installed");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let serve = temp.path().join("serve/api/model/blob");
        std::fs::create_dir_all(&serve).unwrap();
        let payload_a = vec![b'a'; 200_000];
        let payload_b = b"{\"params\":true}\n".to_vec();
        let digest_a = format!("sha256:{}", sha256_hex(&payload_a));
        let digest_b = format!("sha256:{}", sha256_hex(&payload_b));
        std::fs::write(serve.join(&digest_a), &payload_a).unwrap();
        std::fs::write(serve.join(&digest_b), &payload_b).unwrap();
        let base_dir = temp.path().join("models");
        std::fs::create_dir_all(&base_dir).unwrap();

        let resolved = ResolvedModel {
            reference: "example.com/m:1".into(),
            manifest_digest: "sha256:0123456789abcdef0123".into(),
            files: vec![
                crate::model::ModelFile {
                    digest: digest_a.clone(),
                    size: payload_a.len() as u64,
                    filename: "model.gguf".into(),
                    media_type: "application/octet-stream".into(),
                },
                crate::model::ModelFile {
                    digest: digest_b.clone(),
                    size: payload_b.len() as u64,
                    filename: "params.json".into(),
                    media_type: "application/octet-stream".into(),
                },
            ],
            total_bytes: (payload_a.len() + payload_b.len()) as u64,
        };
        let plan = TransferPlan {
            base_dir: base_dir.display().to_string(),
            dest_name: dest_name("qwen", &resolved.manifest_digest),
            resolved,
            blob_url_base: format!(
                "file://{}",
                temp.path().join("serve/api/model/blob").display()
            ),
        };
        let transfer = ShellTransfer {
            poll_interval: Duration::from_millis(50),
            step_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(30),
        };
        let mut shell = LocalShell::spawn();
        let seen = Arc::new(Mutex::new(0u64));
        let seen_cb = seen.clone();
        let outcome = transfer
            .run(
                &mut shell,
                &plan,
                Some("Bearer short-lived-token"),
                &move |n| *seen_cb.lock().unwrap() = n,
                &|| false,
            )
            .unwrap();
        let dest = std::path::PathBuf::from(&outcome.dest_dir);
        assert_eq!(dest, base_dir.join("qwen@sha256-0123456789ab"));
        assert_eq!(std::fs::read(dest.join("model.gguf")).unwrap(), payload_a);
        assert_eq!(std::fs::read(dest.join("params.json")).unwrap(), payload_b);
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dest.join(".aciddog-model.json")).unwrap())
                .unwrap();
        assert_eq!(marker["manifest_digest"], "sha256:0123456789abcdef0123");
        assert_eq!(marker["files"].as_array().unwrap().len(), 2);
        // curl.cfg (with the token) must not survive.
        assert!(!dest.join("curl.cfg").exists());
        assert_eq!(*seen.lock().unwrap(), plan.resolved.total_bytes);
        // Idempotent finalize left no temp dir.
        assert!(!base_dir.join(".tmp").join(&plan.dest_name).exists());
    }

    #[test]
    fn corrupt_blob_is_retried_then_fails() {
        if std::process::Command::new("curl")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: curl not installed");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let serve = temp.path().join("serve/api/model/blob");
        std::fs::create_dir_all(&serve).unwrap();
        let payload = b"good data".to_vec();
        let digest = format!("sha256:{}", sha256_hex(&payload));
        // Serve WRONG content under the digest name.
        std::fs::write(serve.join(&digest), b"evil data").unwrap();
        let base_dir = temp.path().join("models");
        std::fs::create_dir_all(&base_dir).unwrap();
        let resolved = ResolvedModel {
            reference: "example.com/m:1".into(),
            manifest_digest: "sha256:feedfacefeedface".into(),
            files: vec![crate::model::ModelFile {
                digest,
                size: payload.len() as u64,
                filename: "model.gguf".into(),
                media_type: String::new(),
            }],
            total_bytes: payload.len() as u64,
        };
        let plan = TransferPlan {
            base_dir: base_dir.display().to_string(),
            dest_name: dest_name("bad", &resolved.manifest_digest),
            resolved,
            blob_url_base: format!(
                "file://{}",
                temp.path().join("serve/api/model/blob").display()
            ),
        };
        let transfer = ShellTransfer {
            poll_interval: Duration::from_millis(50),
            step_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(30),
        };
        let mut shell = LocalShell::spawn();
        // Anonymous-registry path: no Authorization header at all.
        let error = transfer
            .run(&mut shell, &plan, None, &|_| {}, &|| false)
            .unwrap_err();
        assert!(
            error.to_string().contains("failed verification"),
            "{error:#}"
        );
    }
}
