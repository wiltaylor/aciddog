//! Pull-job state machine: registry → daemon blob cache → target model dir.
//!
//! queued → resolving → fetching_cache → transferring → finalizing → ready
//! with error(resumable) and canceled as terminal exits. Retry resumes
//! byte-exact: the cache keeps `.part` files, the target keeps its
//! digest-keyed `.tmp` dir, and curl resumes with `-C -`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rand::RngCore;

use crate::cache::BlobCache;
use crate::config::TargetConfig;
use crate::daemon::Shared;
use crate::model::{PullJob, PullStatus, ResolvedModel, TargetModel};
use crate::oci::{Reference, RegistryClient};
use crate::transfer::{RcShell, ShellTransfer, TransferPlan, dest_name};

/// Start (or return the existing active) pull of a model preset to a target.
pub fn start(shared: &Arc<Shared>, target: &str, model: &str) -> Result<PullJob> {
    let config = shared.config()?;
    let target_cfg = config
        .targets
        .get(target)
        .with_context(|| format!("unknown target {target:?}"))?
        .clone();
    let preset = config
        .models
        .get(model)
        .with_context(|| format!("unknown model {model:?}"))?
        .clone();
    if preset.reference.is_empty() {
        bail!("model {model:?} has no OCI reference")
    }
    Reference::parse(&preset.reference)?;
    {
        let store = shared.store.lock().unwrap();
        if let Some(existing) = store.active_pull(target, &preset.reference)? {
            return Ok(existing);
        }
    }
    let mut suffix = [0u8; 2];
    rand::rng().fill_bytes(&mut suffix);
    let job = PullJob {
        id: format!(
            "j{:02x}{:02x}{}",
            suffix[0],
            suffix[1],
            Utc::now().timestamp_micros() % 1_000_000
        ),
        reference: preset.reference.clone(),
        manifest_digest: None,
        target: target.to_string(),
        model: model.to_string(),
        status: PullStatus::Queued,
        layers_total: 0,
        layers_done: 0,
        total_bytes: 0,
        done_bytes: 0,
        current_layer: None,
        error: None,
        resumable: false,
        dest_dir: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
        finished_at: None,
    };
    shared.store.lock().unwrap().insert_pull(&job)?;
    spawn(shared, job.id.clone(), target_cfg);
    Ok(job)
}

/// Re-run a failed job (same row, fresh attempt).
pub fn retry(shared: &Arc<Shared>, id: &str) -> Result<PullJob> {
    let mut job = shared
        .store
        .lock()
        .unwrap()
        .pull(id)?
        .with_context(|| format!("unknown pull {id:?}"))?;
    if !job.status.is_terminal() {
        bail!("pull {id:?} is still running")
    }
    if job.status == PullStatus::Ready {
        bail!("pull {id:?} already completed")
    }
    let config = shared.config()?;
    let target_cfg = config
        .targets
        .get(&job.target)
        .with_context(|| format!("target {:?} is no longer configured", job.target))?
        .clone();
    job.status = PullStatus::Queued;
    job.error = None;
    job.finished_at = None;
    shared.store.lock().unwrap().update_pull(&job)?;
    spawn(shared, job.id.clone(), target_cfg);
    Ok(job)
}

pub fn cancel(shared: &Arc<Shared>, id: &str) -> Result<bool> {
    let Some(job) = shared.store.lock().unwrap().pull(id)? else {
        bail!("unknown pull {id:?}")
    };
    if job.status.is_terminal() {
        return Ok(false);
    }
    if let Some(flag) = shared.cancels.lock().unwrap().get(id) {
        flag.store(true, Ordering::SeqCst);
        return Ok(true);
    }
    // Not running in this process (e.g. daemon restarted) — mark directly.
    finish(shared, id, PullStatus::Canceled, None, false);
    Ok(true)
}

fn spawn(shared: &Arc<Shared>, job_id: String, target: TargetConfig) {
    let cancel = Arc::new(AtomicBool::new(false));
    shared
        .cancels
        .lock()
        .unwrap()
        .insert(job_id.clone(), cancel.clone());
    let shared = shared.clone();
    shared.clone().rt.spawn(async move {
        let result = run_pull(&shared, &job_id, &target, &cancel).await;
        shared.cancels.lock().unwrap().remove(&job_id);
        match result {
            Ok(dest) => {
                finish(&shared, &job_id, PullStatus::Ready, Some(dest), false);
            }
            Err(error) => {
                if cancel.load(Ordering::SeqCst) {
                    finish(&shared, &job_id, PullStatus::Canceled, None, false);
                } else {
                    tracing::warn!(job=%job_id, "pull failed: {error:#}");
                    set_error(&shared, &job_id, &format!("{error:#}"));
                }
            }
        }
    });
}

fn finish(
    shared: &Arc<Shared>,
    id: &str,
    status: PullStatus,
    dest: Option<String>,
    resumable: bool,
) {
    let Ok(Some(mut job)) = shared.store.lock().unwrap().pull(id) else {
        return;
    };
    job.status = status;
    job.resumable = resumable;
    if let Some(dest) = dest {
        job.dest_dir = Some(dest);
        job.done_bytes = job.total_bytes;
        job.layers_done = job.layers_total;
    }
    job.finished_at = Some(Utc::now().to_rfc3339());
    let _ = shared.store.lock().unwrap().update_pull(&job);
}

fn set_error(shared: &Arc<Shared>, id: &str, message: &str) {
    let Ok(Some(mut job)) = shared.store.lock().unwrap().pull(id) else {
        return;
    };
    job.status = PullStatus::Error;
    job.error = Some(message.to_string());
    // Resumable once the manifest resolved: cache/tmp state survives.
    job.resumable = job.manifest_digest.is_some();
    job.finished_at = Some(Utc::now().to_rfc3339());
    let _ = shared.store.lock().unwrap().update_pull(&job);
}

fn update<F: FnOnce(&mut PullJob)>(shared: &Arc<Shared>, id: &str, apply: F) {
    let store = shared.store.lock().unwrap();
    if let Ok(Some(mut job)) = store.pull(id) {
        apply(&mut job);
        let _ = store.update_pull(&job);
    }
}

async fn run_pull(
    shared: &Arc<Shared>,
    job_id: &str,
    target: &TargetConfig,
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let canceled = || cancel.load(Ordering::SeqCst);
    let job = shared
        .store
        .lock()
        .unwrap()
        .pull(job_id)?
        .context("pull job vanished")?;

    // --- resolving --------------------------------------------------------
    update(shared, job_id, |j| j.status = PullStatus::Resolving);
    let mut reference = Reference::parse(&job.reference)?;
    // A registered registry may allow plain HTTP (self-hosted LAN registry).
    if let Some(registry) = shared
        .store
        .lock()
        .unwrap()
        .registry_for_host(&reference.host)?
        && registry.insecure
    {
        reference.insecure = true;
    }
    let auth = shared.creds.auth_for(&reference.host)?;
    let client = RegistryClient::new()?;
    let resolved = client.resolve(&reference, auth.as_ref()).await?;
    shared.store.lock().unwrap().upsert_model(&resolved)?;
    update(shared, job_id, |j| {
        j.manifest_digest = Some(resolved.manifest_digest.clone());
        j.layers_total = resolved.files.len() as u32;
        j.total_bytes = resolved.total_bytes;
    });
    if canceled() {
        bail!("canceled")
    }

    // Already installed on this target?
    let already_installed = {
        let store = shared.store.lock().unwrap();
        store
            .target_models(Some(&target.name))?
            .into_iter()
            .find(|m| m.manifest_digest == resolved.manifest_digest)
    };
    if let Some(installed) = already_installed {
        return Ok(installed.dest_dir);
    }

    // --- fetching_cache (local targets only) --------------------------------
    // Remote targets download straight from the registry; only a local
    // target stages blobs in the on-disk cache (which IS the target host).
    if target.machine == "local" {
        update(shared, job_id, |j| j.status = PullStatus::FetchingCache);
        fetch_cache(
            shared,
            job_id,
            &client,
            &reference,
            &resolved,
            auth.as_ref(),
            cancel,
        )
        .await?;
    }
    if canceled() {
        bail!("canceled")
    }

    // --- transferring -------------------------------------------------------
    update(shared, job_id, |j| {
        j.status = PullStatus::Transferring;
        j.done_bytes = 0;
        j.current_layer = None;
    });
    let dest = dest_name(&job.model, &resolved.manifest_digest);
    let dest_dir = if target.machine == "local" {
        let cache = shared.cache.clone();
        let resolved = resolved.clone();
        let model_dir = target.model_dir.clone();
        let dest = dest.clone();
        tokio::task::spawn_blocking(move || install_local(&cache, &resolved, &model_dir, &dest))
            .await??
    } else {
        // Remote targets fetch blobs straight from the registry — nothing
        // is staged on the daemon host. The daemon mints the Authorization
        // header (short-lived pull-scoped token where the registry has a
        // token service).
        let auth_header = client.blob_auth_header(&reference, auth.as_ref()).await?;
        let plan = TransferPlan {
            base_dir: target.model_dir.clone(),
            dest_name: dest.clone(),
            resolved: resolved.clone(),
            blob_url_base: reference.blob_url_base(),
        };
        let machine = target.machine.clone();
        let progress = progress_writer(shared.clone(), job_id.to_string(), 0);
        let cancel_flag = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<String> {
            let rc = crate::rc::RemoteControl::resolve()?;
            let mut shell = RcShell::open(&rc, &machine)?;
            let outcome = ShellTransfer::default().run(
                &mut shell,
                &plan,
                auth_header.as_deref(),
                &progress,
                &move || cancel_flag.load(Ordering::SeqCst),
            )?;
            Ok(outcome.dest_dir)
        })
        .await??
    };

    // --- finalizing ---------------------------------------------------------
    update(shared, job_id, |j| j.status = PullStatus::Finalizing);
    shared
        .store
        .lock()
        .unwrap()
        .set_target_model(&TargetModel {
            target: target.name.clone(),
            manifest_digest: resolved.manifest_digest.clone(),
            reference: job.reference.clone(),
            dest_dir: dest_dir.clone(),
            installed_at: Utc::now().to_rfc3339(),
        })?;
    Ok(dest_dir)
}

/// Throttled done_bytes writer (at most one SQLite write per second).
fn progress_writer(
    shared: Arc<Shared>,
    job_id: String,
    done_base: u64,
) -> Box<dyn Fn(u64) + Send + Sync> {
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(2));
    Box::new(move |bytes| {
        let mut last = last.lock().unwrap();
        if last.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        *last = std::time::Instant::now();
        update(&shared, &job_id, |j| j.done_bytes = done_base + bytes);
    })
}

/// Stage every blob of a resolved model in the local cache (local targets).
async fn fetch_cache(
    shared: &Arc<Shared>,
    job_id: &str,
    client: &RegistryClient,
    reference: &Reference,
    resolved: &crate::model::ResolvedModel,
    auth: Option<&crate::creds::RegistryAuth>,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    for (index, file) in resolved.files.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            bail!("canceled")
        }
        update(shared, job_id, |j| {
            j.current_layer = Some(file.digest.clone());
            j.layers_done = index as u32;
        });
        let done_base: u64 = resolved.files[..index].iter().map(|f| f.size).sum();
        let progress = progress_writer(shared.clone(), job_id.to_string(), done_base);
        shared
            .cache
            .ensure(client, reference, &file.digest, file.size, auth, &progress)
            .await?;
        shared
            .store
            .lock()
            .unwrap()
            .set_blob(&file.digest, file.size, true)?;
    }
    Ok(())
}

/// Local-target install: copy complete cache blobs into the model dir with
/// an atomic tmp-dir + rename, mirroring the remote finalize step.
fn install_local(
    cache: &BlobCache,
    resolved: &ResolvedModel,
    model_dir: &str,
    dest: &str,
) -> Result<String> {
    let base = std::path::Path::new(model_dir);
    let tmp = base.join(".tmp").join(dest);
    let final_dir = base.join(dest);
    std::fs::create_dir_all(&tmp)?;
    for file in &resolved.files {
        let source = cache.path(&file.digest);
        let dest_path = tmp.join(&file.filename);
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&source, &dest_path)
            .with_context(|| format!("copy blob {} into place", file.digest))?;
    }
    let marker = serde_json::json!({
        "manifest_digest": resolved.manifest_digest,
        "reference": resolved.reference,
        "files": resolved.files.iter().map(|f| serde_json::json!({
            "filename": f.filename, "digest": f.digest, "size": f.size,
        })).collect::<Vec<_>>(),
    });
    std::fs::write(tmp.join(".aciddog-model.json"), format!("{marker}\n"))?;
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)?;
    }
    std::fs::rename(&tmp, &final_dir)?;
    Ok(final_dir.display().to_string())
}

/// Boot reconcile: jobs stranded mid-flight by a daemon restart become
/// resumable errors.
pub fn reconcile(shared: &Arc<Shared>) {
    let jobs = match shared.store.lock().unwrap().live_pulls() {
        Ok(jobs) => jobs,
        Err(_) => return,
    };
    for job in jobs {
        tracing::info!(job=%job.id, "marking interrupted pull as resumable");
        update(shared, &job.id, |j| {
            j.status = PullStatus::Error;
            j.error = Some("daemon restarted mid-pull; retry to resume".into());
            j.resumable = true;
            j.finished_at = Some(Utc::now().to_rfc3339());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelFile;

    #[test]
    fn local_install_copies_and_writes_marker() {
        let temp = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(temp.path().join("cache"));
        std::fs::create_dir_all(temp.path().join("cache/sha256")).unwrap();
        std::fs::write(temp.path().join("cache/sha256/aaa"), b"weights").unwrap();
        std::fs::write(temp.path().join("cache/sha256/bbb"), b"params").unwrap();
        let resolved = ResolvedModel {
            reference: "reg/m:1".into(),
            manifest_digest: "sha256:cafe0123456789".into(),
            files: vec![
                ModelFile {
                    digest: "sha256:aaa".into(),
                    size: 7,
                    filename: "model.gguf".into(),
                    media_type: String::new(),
                },
                ModelFile {
                    digest: "sha256:bbb".into(),
                    size: 6,
                    filename: "extra/params.json".into(),
                    media_type: String::new(),
                },
            ],
            total_bytes: 13,
        };
        let model_dir = temp.path().join("models");
        let dest = install_local(
            &cache,
            &resolved,
            &model_dir.display().to_string(),
            "qwen@sha256-cafe01234567",
        )
        .unwrap();
        let dest = std::path::PathBuf::from(dest);
        assert_eq!(std::fs::read(dest.join("model.gguf")).unwrap(), b"weights");
        assert_eq!(
            std::fs::read(dest.join("extra/params.json")).unwrap(),
            b"params"
        );
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dest.join(".aciddog-model.json")).unwrap())
                .unwrap();
        assert_eq!(marker["manifest_digest"], "sha256:cafe0123456789");
        // Re-install over an existing dir succeeds (idempotent).
        install_local(
            &cache,
            &resolved,
            &model_dir.display().to_string(),
            "qwen@sha256-cafe01234567",
        )
        .unwrap();
    }
}
