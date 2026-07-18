//! Hugging Face → registry import jobs (mirrors pull.rs):
//! queued → downloading → pushing → ready, with error and canceled as
//! terminal exits. Files stream from the hub into a temp dir under the
//! daemon's state dir (sha256 computed on the way), then push to the
//! registered registry as an ORAS-style file artifact. No resume — a failed
//! import is retried by starting a fresh one.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use futures::StreamExt;
use rand::RngCore;
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::daemon::Shared;
use crate::hf;
use crate::model::{ImportJob, ImportStatus, Registry, valid_oci_repository, valid_oci_tag};
use crate::oci::{Reference, RegistryClient};

const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024 * 1024; // 100 GiB
const EMPTY_CONFIG: &[u8] = b"{}";
const EMPTY_CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.empty.v1+json";
const TITLE_ANNOTATION: &str = "org.opencontainers.image.title";

/// Start an import of selected HF files into a registered registry.
pub fn start(
    shared: &Arc<Shared>,
    registry: &str,
    hf_repo: &str,
    files: Vec<String>,
    repository: &str,
    tag: &str,
) -> Result<ImportJob> {
    let reg = shared
        .store
        .lock()
        .unwrap()
        .registry(registry)?
        .with_context(|| format!("unknown registry {registry:?}"))?;
    if !hf::valid_repo(hf_repo) {
        bail!("invalid Hugging Face repo id {hf_repo:?}")
    }
    if files.is_empty() {
        bail!("select at least one file to import")
    }
    for file in &files {
        if !hf::valid_file(file) {
            bail!("invalid file path {file:?}")
        }
    }
    if !valid_oci_repository(repository) {
        bail!("repository must be lowercase OCI path segments (e.g. qwen-qwen2.5-7b-gguf)")
    }
    if !valid_oci_tag(tag) {
        bail!("invalid tag {tag:?}")
    }
    let mut suffix = [0u8; 2];
    rand::rng().fill_bytes(&mut suffix);
    let job = ImportJob {
        id: format!(
            "i{:02x}{:02x}{}",
            suffix[0],
            suffix[1],
            Utc::now().timestamp_micros() % 1_000_000
        ),
        hf_repo: hf_repo.to_string(),
        files,
        registry: registry.to_string(),
        repository: repository.to_string(),
        tag: tag.to_string(),
        status: ImportStatus::Queued,
        total_bytes: 0,
        done_bytes: 0,
        error: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
        finished_at: None,
    };
    shared.store.lock().unwrap().insert_import(&job)?;
    spawn(shared, job.id.clone(), reg);
    Ok(job)
}

pub fn cancel(shared: &Arc<Shared>, id: &str) -> Result<bool> {
    let Some(job) = shared.store.lock().unwrap().import(id)? else {
        bail!("unknown import {id:?}")
    };
    if job.status.is_terminal() {
        return Ok(false);
    }
    if let Some(flag) = shared.cancels.lock().unwrap().get(id) {
        flag.store(true, Ordering::SeqCst);
        return Ok(true);
    }
    // Not running in this process (daemon restarted) — mark directly.
    finish(shared, id, ImportStatus::Canceled);
    Ok(true)
}

fn temp_dir(shared: &Arc<Shared>, job_id: &str) -> PathBuf {
    shared.dirs.state.join("hf-imports").join(job_id)
}

fn spawn(shared: &Arc<Shared>, job_id: String, registry: Registry) {
    let cancel = Arc::new(AtomicBool::new(false));
    shared
        .cancels
        .lock()
        .unwrap()
        .insert(job_id.clone(), cancel.clone());
    let shared = shared.clone();
    shared.clone().rt.spawn(async move {
        let result = run_import(&shared, &job_id, &registry, &cancel).await;
        shared.cancels.lock().unwrap().remove(&job_id);
        let _ = tokio::fs::remove_dir_all(temp_dir(&shared, &job_id)).await;
        match result {
            Ok(()) => finish(&shared, &job_id, ImportStatus::Ready),
            Err(error) => {
                if cancel.load(Ordering::SeqCst) {
                    finish(&shared, &job_id, ImportStatus::Canceled);
                } else {
                    tracing::warn!(job=%job_id, "import failed: {error:#}");
                    set_error(&shared, &job_id, &format!("{error:#}"));
                }
            }
        }
    });
}

fn finish(shared: &Arc<Shared>, id: &str, status: ImportStatus) {
    update(shared, id, |j| {
        j.status = status;
        if status == ImportStatus::Ready {
            j.done_bytes = j.total_bytes;
        }
        j.finished_at = Some(Utc::now().to_rfc3339());
    });
}

fn set_error(shared: &Arc<Shared>, id: &str, message: &str) {
    update(shared, id, |j| {
        j.status = ImportStatus::Error;
        j.error = Some(message.to_string());
        j.finished_at = Some(Utc::now().to_rfc3339());
    });
}

fn update<F: FnOnce(&mut ImportJob)>(shared: &Arc<Shared>, id: &str, apply: F) {
    let store = shared.store.lock().unwrap();
    if let Ok(Some(mut job)) = store.import(id) {
        apply(&mut job);
        let _ = store.update_import(&job);
    }
}

/// Throttled done_bytes writer (at most one SQLite write per second).
fn progress_writer(
    shared: Arc<Shared>,
    job_id: String,
    done_base: u64,
) -> Arc<dyn Fn(u64) + Send + Sync> {
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(2));
    Arc::new(move |bytes| {
        let mut last = last.lock().unwrap();
        if last.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        *last = std::time::Instant::now();
        update(&shared, &job_id, |j| j.done_bytes = done_base + bytes);
    })
}

/// One staged (downloaded + hashed) file, ready to push as a layer.
struct StagedFile {
    /// Original HF path (becomes the title annotation).
    name: String,
    path: PathBuf,
    digest: String,
    size: u64,
}

async fn run_import(
    shared: &Arc<Shared>,
    job_id: &str,
    registry: &Registry,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    let canceled = || cancel.load(Ordering::SeqCst);
    let job = shared
        .store
        .lock()
        .unwrap()
        .import(job_id)?
        .context("import job vanished")?;

    // --- downloading ------------------------------------------------------
    update(shared, job_id, |j| j.status = ImportStatus::Downloading);
    // Best-effort total from the hub's file listing (0 for unknown sizes).
    if let Ok(listing) = hf::files(&job.hf_repo).await {
        let total: u64 = job
            .files
            .iter()
            .filter_map(|f| listing.iter().find(|l| &l.path == f))
            .map(|l| l.size)
            .sum();
        update(shared, job_id, |j| j.total_bytes = total);
    }
    let temp = temp_dir(shared, job_id);
    tokio::fs::create_dir_all(&temp).await?;
    let http = hf::client()?;
    let mut staged: Vec<StagedFile> = Vec::new();
    let mut done_base = 0u64;
    for (index, file) in job.files.iter().enumerate() {
        if canceled() {
            bail!("canceled")
        }
        let dest = temp.join(format!("f{index}"));
        let url = hf::resolve_url(&job.hf_repo, file);
        let response = hf::with_token(http.get(&url)).send().await?;
        if !response.status().is_success() {
            bail!(
                "Hugging Face download failed ({}) for {file}",
                response.status()
            )
        }
        let progress = progress_writer(shared.clone(), job_id.to_string(), done_base);
        let mut hasher = sha2::Sha256::new();
        let mut out = tokio::fs::File::create(&dest).await?;
        let mut stream = response.bytes_stream();
        let mut written = 0u64;
        while let Some(chunk) = stream.next().await {
            if canceled() {
                bail!("canceled")
            }
            let chunk = chunk.context("Hugging Face download interrupted")?;
            written += chunk.len() as u64;
            if written > MAX_FILE_BYTES {
                bail!("file {file} exceeds the 100 GiB import limit")
            }
            hasher.update(&chunk);
            out.write_all(&chunk).await?;
            progress(written);
        }
        out.flush().await?;
        out.sync_all().await?;
        staged.push(StagedFile {
            name: file.clone(),
            path: dest,
            digest: format!("sha256:{}", crate::token::hex_encode(&hasher.finalize())),
            size: written,
        });
        done_base += written;
    }
    // Sizes are exact now; the push phase reuses the same total.
    let total: u64 = staged.iter().map(|f| f.size).sum();
    update(shared, job_id, |j| {
        j.total_bytes = total;
        j.done_bytes = total;
    });
    if canceled() {
        bail!("canceled")
    }

    // --- pushing ----------------------------------------------------------
    update(shared, job_id, |j| {
        j.status = ImportStatus::Pushing;
        j.done_bytes = 0;
    });
    let reference = Reference {
        host: registry.host.clone(),
        repository: job.repository.clone(),
        selector: job.tag.clone(),
        is_digest: false,
        insecure: registry.insecure,
    };
    let auth = shared.creds.auth_for(&registry.host)?;
    let client = RegistryClient::new()?;
    let scope = format!("repository:{}:pull,push", reference.repository);
    let auth_header = client
        .auth_header_for(&reference, auth.as_ref(), &scope)
        .await?;
    let pusher = Pusher {
        http: hf::client()?,
        base: reference.base(),
        repository: job.repository.clone(),
        auth: auth_header,
    };
    let mut done_base = 0u64;
    for file in &staged {
        if canceled() {
            bail!("canceled")
        }
        let progress = progress_writer(shared.clone(), job_id.to_string(), done_base);
        pusher.push_file(file, progress, cancel.clone()).await?;
        done_base += file.size;
        update(shared, job_id, |j| j.done_bytes = done_base);
    }
    // The standard empty config blob.
    let empty_digest = format!(
        "sha256:{}",
        crate::token::hex_encode(&sha2::Sha256::digest(EMPTY_CONFIG))
    );
    pusher.push_bytes(&empty_digest, EMPTY_CONFIG).await?;
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": EMPTY_CONFIG_MEDIA_TYPE,
            "digest": empty_digest,
            "size": EMPTY_CONFIG.len(),
        },
        "layers": staged.iter().map(|f| serde_json::json!({
            "mediaType": "application/octet-stream",
            "digest": f.digest,
            "size": f.size,
            "annotations": {TITLE_ANNOTATION: f.name},
        })).collect::<Vec<_>>(),
    });
    pusher.put_manifest(&job.tag, &manifest).await?;
    Ok(())
}

/// Minimal OCI push client: HEAD-skip → POST upload session → PUT monolithic
/// blob → PUT manifest, all with one pre-minted Authorization header.
struct Pusher {
    http: reqwest::Client,
    base: String,
    repository: String,
    auth: Option<String>,
}

impl Pusher {
    fn req(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.request(method, url);
        if let Some(auth) = &self.auth {
            req = req.header("Authorization", auth);
        }
        req
    }

    /// Resolve an upload `Location` (relative locations resolve against the
    /// registry base).
    fn resolve_location(&self, location: &str) -> String {
        if location.starts_with("http://") || location.starts_with("https://") {
            location.to_string()
        } else if location.starts_with('/') {
            format!("{}{location}", self.base)
        } else {
            format!("{}/{location}", self.base)
        }
    }

    async fn blob_exists(&self, digest: &str) -> Result<bool> {
        let url = format!("{}/v2/{}/blobs/{digest}", self.base, self.repository);
        let response = self.req(reqwest::Method::HEAD, &url).send().await?;
        Ok(response.status() == reqwest::StatusCode::OK)
    }

    async fn upload_url(&self, digest: &str) -> Result<String> {
        let url = format!("{}/v2/{}/blobs/uploads/", self.base, self.repository);
        let response = self.req(reqwest::Method::POST, &url).send().await?;
        if !response.status().is_success() {
            bail!("blob upload start failed ({})", response.status())
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .context("registry returned no upload Location")?;
        let location = self.resolve_location(location);
        let sep = if location.contains('?') { '&' } else { '?' };
        Ok(format!("{location}{sep}digest={digest}"))
    }

    /// Push a staged file as a blob, streaming from disk.
    async fn push_file(
        &self,
        file: &StagedFile,
        progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancel: Arc<AtomicBool>,
    ) -> Result<()> {
        if self.blob_exists(&file.digest).await? {
            progress(file.size);
            return Ok(());
        }
        let url = self.upload_url(&file.digest).await?;
        let source = tokio::fs::File::open(&file.path).await?;
        let stream = futures::stream::try_unfold((source, 0u64), move |(mut source, sent)| {
            let progress = progress.clone();
            let cancel = cancel.clone();
            async move {
                if cancel.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("canceled"));
                }
                let mut buf = vec![0u8; 1024 * 1024];
                let n = source.read(&mut buf).await?;
                if n == 0 {
                    return Ok(None);
                }
                buf.truncate(n);
                let sent = sent + n as u64;
                progress(sent);
                Ok(Some((buf, (source, sent))))
            }
        });
        let response = self
            .req(reqwest::Method::PUT, &url)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", file.size)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await?;
        if !response.status().is_success() {
            bail!(
                "blob upload failed ({}) for {}",
                response.status(),
                file.digest
            )
        }
        Ok(())
    }

    /// Push a small in-memory blob (the empty config).
    async fn push_bytes(&self, digest: &str, bytes: &'static [u8]) -> Result<()> {
        if self.blob_exists(digest).await? {
            return Ok(());
        }
        let url = self.upload_url(digest).await?;
        let response = self
            .req(reqwest::Method::PUT, &url)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", bytes.len())
            .body(bytes)
            .send()
            .await?;
        if !response.status().is_success() {
            bail!("config blob upload failed ({})", response.status())
        }
        Ok(())
    }

    async fn put_manifest(&self, tag: &str, manifest: &serde_json::Value) -> Result<()> {
        let url = format!("{}/v2/{}/manifests/{tag}", self.base, self.repository);
        let response = self
            .req(reqwest::Method::PUT, &url)
            .header("Content-Type", "application/vnd.oci.image.manifest.v1+json")
            .body(serde_json::to_vec(manifest)?)
            .send()
            .await?;
        if !response.status().is_success() {
            bail!("manifest push failed ({})", response.status())
        }
        Ok(())
    }
}

/// Boot reconcile: imports stranded mid-flight by a daemon restart become
/// errors (no resume — start a fresh import).
pub fn reconcile(shared: &Arc<Shared>) {
    let jobs = match shared.store.lock().unwrap().live_imports() {
        Ok(jobs) => jobs,
        Err(_) => return,
    };
    for job in jobs {
        tracing::info!(job=%job.id, "marking interrupted import as failed");
        update(shared, &job.id, |j| {
            j.status = ImportStatus::Error;
            j.error = Some("daemon restarted mid-import; start it again".into());
            j.finished_at = Some(Utc::now().to_rfc3339());
        });
        let _ = std::fs::remove_dir_all(temp_dir(shared, &job.id));
    }
}
