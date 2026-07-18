use std::path::Path;

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::config::TargetConfig;
use crate::model::{
    DeployDef, DeployStatus, Deployment, HardwareInfo, ImportJob, ImportStatus, PullJob,
    PullStatus, Registry, TargetModel,
};

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS deployments(
               id TEXT PRIMARY KEY, name TEXT NOT NULL,
               target TEXT NOT NULL, model TEXT NOT NULL, runner TEXT NOT NULL,
               overrides_json TEXT NOT NULL, compose_project TEXT NOT NULL,
               compose_path TEXT NOT NULL, api_port INTEGER NOT NULL,
               model_path TEXT NOT NULL, status TEXT NOT NULL, error TEXT,
               created_at TEXT NOT NULL, stopped_at TEXT);
             CREATE TABLE IF NOT EXISTS target_hardware(
               target TEXT PRIMARY KEY, json TEXT NOT NULL, probed_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS models(
               manifest_digest TEXT PRIMARY KEY, reference TEXT NOT NULL,
               files_json TEXT NOT NULL, total_bytes INTEGER NOT NULL,
               resolved_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS blobs(
               digest TEXT PRIMARY KEY, size INTEGER NOT NULL,
               state TEXT NOT NULL, last_used TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pull_jobs(
               id TEXT PRIMARY KEY, reference TEXT NOT NULL, manifest_digest TEXT,
               target TEXT NOT NULL, model TEXT NOT NULL, status TEXT NOT NULL,
               layers_total INTEGER NOT NULL DEFAULT 0,
               layers_done INTEGER NOT NULL DEFAULT 0,
               total_bytes INTEGER NOT NULL DEFAULT 0,
               done_bytes INTEGER NOT NULL DEFAULT 0,
               current_layer TEXT, error TEXT,
               resumable INTEGER NOT NULL DEFAULT 0, dest_dir TEXT,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL, finished_at TEXT);
             CREATE UNIQUE INDEX IF NOT EXISTS active_pull_per_target
               ON pull_jobs(target, reference)
               WHERE status NOT IN ('ready','error','canceled');
             CREATE TABLE IF NOT EXISTS target_models(
               target TEXT NOT NULL, manifest_digest TEXT NOT NULL,
               reference TEXT NOT NULL, dest_dir TEXT NOT NULL,
               installed_at TEXT NOT NULL,
               PRIMARY KEY(target, manifest_digest));
             CREATE TABLE IF NOT EXISTS registries(
               name TEXT PRIMARY KEY, host TEXT NOT NULL,
               insecure INTEGER NOT NULL DEFAULT 0,
               created_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS import_jobs(
               id TEXT PRIMARY KEY, hf_repo TEXT NOT NULL, files_json TEXT NOT NULL,
               registry TEXT NOT NULL, repository TEXT NOT NULL, tag TEXT NOT NULL,
               status TEXT NOT NULL,
               total_bytes INTEGER NOT NULL DEFAULT 0,
               done_bytes INTEGER NOT NULL DEFAULT 0,
               error TEXT,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL, finished_at TEXT);
             CREATE TABLE IF NOT EXISTS targets(
               name TEXT PRIMARY KEY, machine TEXT NOT NULL,
               model_dir TEXT NOT NULL, deploy_dir TEXT NOT NULL,
               unified_memory INTEGER,
               created_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS model_presets(
               name TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS runner_presets(
               name TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS deploy_defs(
               name TEXT PRIMARY KEY, target TEXT NOT NULL,
               model TEXT NOT NULL, runner TEXT NOT NULL,
               options_json TEXT NOT NULL, api_port INTEGER,
               created_at TEXT NOT NULL);",
        )?;
        Ok(Self { db })
    }

    // --- deployments -----------------------------------------------------

    pub fn insert_deploy(&self, d: &Deployment) -> Result<()> {
        self.db.execute(
            "INSERT INTO deployments(id,name,target,model,runner,overrides_json,compose_project,compose_path,api_port,model_path,status,error,created_at,stopped_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                d.id, d.name, d.target, d.model, d.runner, d.overrides_json,
                d.compose_project, d.compose_path, d.api_port, d.model_path,
                d.status.as_str(), d.error, d.created_at, d.stopped_at,
            ],
        )?;
        Ok(())
    }

    pub fn update_deploy(&self, d: &Deployment) -> Result<()> {
        self.db.execute(
            "UPDATE deployments SET status=?,error=?,stopped_at=?,api_port=?,model_path=? WHERE id=?",
            params![d.status.as_str(), d.error, d.stopped_at, d.api_port, d.model_path, d.id],
        )?;
        Ok(())
    }

    pub fn deploy(&self, key: &str) -> Result<Option<Deployment>> {
        self.db
            .query_row(
                &format!("{SELECT_DEPLOY} WHERE id=? OR name=?"),
                params![key, key],
                row_deploy,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn deploys(&self) -> Result<Vec<Deployment>> {
        let mut q = self
            .db
            .prepare(&format!("{SELECT_DEPLOY} ORDER BY created_at"))?;
        Ok(q.query_map([], row_deploy)?
            .filter_map(Result::ok)
            .collect())
    }

    pub fn live_deploys(&self) -> Result<Vec<Deployment>> {
        Ok(self
            .deploys()?
            .into_iter()
            .filter(|d| d.status.is_live() || d.status == DeployStatus::Stopping)
            .collect())
    }

    // --- target hardware ---------------------------------------------------

    pub fn hardware(&self, target: &str) -> Result<Option<HardwareInfo>> {
        let json: Option<String> = self
            .db
            .query_row(
                "SELECT json FROM target_hardware WHERE target=?",
                [target],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn set_hardware(&self, target: &str, hw: &HardwareInfo) -> Result<()> {
        self.db.execute(
            "INSERT INTO target_hardware(target,json,probed_at) VALUES(?,?,?)
             ON CONFLICT(target) DO UPDATE SET json=excluded.json, probed_at=excluded.probed_at",
            params![target, serde_json::to_string(hw)?, hw.probed_at],
        )?;
        Ok(())
    }

    // --- resolved models + blob cache metadata -----------------------------

    pub fn upsert_model(&self, m: &crate::model::ResolvedModel) -> Result<()> {
        self.db.execute(
            "INSERT INTO models(manifest_digest,reference,files_json,total_bytes,resolved_at)
             VALUES(?,?,?,?,?)
             ON CONFLICT(manifest_digest) DO UPDATE SET
               reference=excluded.reference, files_json=excluded.files_json,
               total_bytes=excluded.total_bytes, resolved_at=excluded.resolved_at",
            params![
                m.manifest_digest,
                m.reference,
                serde_json::to_string(&m.files)?,
                m.total_bytes,
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn resolved_model(
        &self,
        manifest_digest: &str,
    ) -> Result<Option<crate::model::ResolvedModel>> {
        self.db
            .query_row(
                "SELECT reference,files_json,total_bytes FROM models WHERE manifest_digest=?",
                [manifest_digest],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u64>(2)?,
                    ))
                },
            )
            .optional()?
            .map(|(reference, files_json, total_bytes)| {
                Ok(crate::model::ResolvedModel {
                    reference,
                    manifest_digest: manifest_digest.to_string(),
                    files: serde_json::from_str(&files_json)?,
                    total_bytes,
                })
            })
            .transpose()
    }

    pub fn set_blob(&self, digest: &str, size: u64, complete: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO blobs(digest,size,state,last_used) VALUES(?,?,?,?)
             ON CONFLICT(digest) DO UPDATE SET
               size=excluded.size, state=excluded.state, last_used=excluded.last_used",
            params![
                digest,
                size,
                if complete { "complete" } else { "partial" },
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    // --- pull jobs ----------------------------------------------------------

    pub fn insert_pull(&self, j: &PullJob) -> Result<()> {
        self.db.execute(
            "INSERT INTO pull_jobs(id,reference,manifest_digest,target,model,status,layers_total,layers_done,total_bytes,done_bytes,current_layer,error,resumable,dest_dir,created_at,updated_at,finished_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                j.id, j.reference, j.manifest_digest, j.target, j.model,
                j.status.as_str(), j.layers_total, j.layers_done, j.total_bytes,
                j.done_bytes, j.current_layer, j.error, j.resumable, j.dest_dir,
                j.created_at, j.updated_at, j.finished_at,
            ],
        )?;
        Ok(())
    }

    pub fn update_pull(&self, j: &PullJob) -> Result<()> {
        self.db.execute(
            "UPDATE pull_jobs SET manifest_digest=?,status=?,layers_total=?,layers_done=?,total_bytes=?,done_bytes=?,current_layer=?,error=?,resumable=?,dest_dir=?,updated_at=?,finished_at=? WHERE id=?",
            params![
                j.manifest_digest, j.status.as_str(), j.layers_total, j.layers_done,
                j.total_bytes, j.done_bytes, j.current_layer, j.error, j.resumable,
                j.dest_dir, Utc::now().to_rfc3339(), j.finished_at, j.id,
            ],
        )?;
        Ok(())
    }

    pub fn pull(&self, id: &str) -> Result<Option<PullJob>> {
        self.db
            .query_row(&format!("{SELECT_PULL} WHERE id=?"), [id], row_pull)
            .optional()
            .map_err(Into::into)
    }

    pub fn pulls(&self, target: Option<&str>) -> Result<Vec<PullJob>> {
        match target {
            Some(t) => {
                let mut q = self
                    .db
                    .prepare(&format!("{SELECT_PULL} WHERE target=? ORDER BY created_at"))?;
                Ok(q.query_map([t], row_pull)?.filter_map(Result::ok).collect())
            }
            None => {
                let mut q = self
                    .db
                    .prepare(&format!("{SELECT_PULL} ORDER BY created_at"))?;
                Ok(q.query_map([], row_pull)?.filter_map(Result::ok).collect())
            }
        }
    }

    /// An active (non-terminal) pull for the same target+reference, if any.
    pub fn active_pull(&self, target: &str, reference: &str) -> Result<Option<PullJob>> {
        self.db
            .query_row(
                &format!(
                    "{SELECT_PULL} WHERE target=? AND reference=? AND status NOT IN ('ready','error','canceled')"
                ),
                params![target, reference],
                row_pull,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn live_pulls(&self) -> Result<Vec<PullJob>> {
        Ok(self
            .pulls(None)?
            .into_iter()
            .filter(|j| !j.status.is_terminal())
            .collect())
    }

    // --- import jobs --------------------------------------------------------

    /// Insert an import job, pruning terminal history beyond the newest 50.
    pub fn insert_import(&self, j: &ImportJob) -> Result<()> {
        self.db.execute(
            "INSERT INTO import_jobs(id,hf_repo,files_json,registry,repository,tag,status,total_bytes,done_bytes,error,created_at,updated_at,finished_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                j.id, j.hf_repo, serde_json::to_string(&j.files)?, j.registry,
                j.repository, j.tag, j.status.as_str(), j.total_bytes, j.done_bytes,
                j.error, j.created_at, j.updated_at, j.finished_at,
            ],
        )?;
        self.db.execute(
            "DELETE FROM import_jobs
             WHERE status IN ('ready','error','canceled')
               AND id NOT IN (SELECT id FROM import_jobs ORDER BY created_at DESC, id DESC LIMIT 50)",
            [],
        )?;
        Ok(())
    }

    pub fn update_import(&self, j: &ImportJob) -> Result<()> {
        self.db.execute(
            "UPDATE import_jobs SET status=?,total_bytes=?,done_bytes=?,error=?,updated_at=?,finished_at=? WHERE id=?",
            params![
                j.status.as_str(), j.total_bytes, j.done_bytes, j.error,
                Utc::now().to_rfc3339(), j.finished_at, j.id,
            ],
        )?;
        Ok(())
    }

    pub fn import(&self, id: &str) -> Result<Option<ImportJob>> {
        self.db
            .query_row(&format!("{SELECT_IMPORT} WHERE id=?"), [id], row_import)
            .optional()
            .map_err(Into::into)
    }

    /// All import jobs, newest first.
    pub fn imports(&self) -> Result<Vec<ImportJob>> {
        let mut q = self.db.prepare(&format!(
            "{SELECT_IMPORT} ORDER BY created_at DESC, id DESC"
        ))?;
        Ok(q.query_map([], row_import)?
            .filter_map(Result::ok)
            .collect())
    }

    pub fn live_imports(&self) -> Result<Vec<ImportJob>> {
        Ok(self
            .imports()?
            .into_iter()
            .filter(|j| !j.status.is_terminal())
            .collect())
    }

    // --- installed models ---------------------------------------------------

    pub fn set_target_model(&self, m: &TargetModel) -> Result<()> {
        self.db.execute(
            "INSERT INTO target_models(target,manifest_digest,reference,dest_dir,installed_at)
             VALUES(?,?,?,?,?)
             ON CONFLICT(target,manifest_digest) DO UPDATE SET
               reference=excluded.reference, dest_dir=excluded.dest_dir,
               installed_at=excluded.installed_at",
            params![
                m.target,
                m.manifest_digest,
                m.reference,
                m.dest_dir,
                m.installed_at
            ],
        )?;
        Ok(())
    }

    pub fn target_models(&self, target: Option<&str>) -> Result<Vec<TargetModel>> {
        let row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<TargetModel> {
            Ok(TargetModel {
                target: r.get(0)?,
                manifest_digest: r.get(1)?,
                reference: r.get(2)?,
                dest_dir: r.get(3)?,
                installed_at: r.get(4)?,
            })
        };
        const SELECT: &str =
            "SELECT target,manifest_digest,reference,dest_dir,installed_at FROM target_models";
        match target {
            Some(t) => {
                let mut q = self.db.prepare(&format!("{SELECT} WHERE target=?"))?;
                Ok(q.query_map([t], row)?.filter_map(Result::ok).collect())
            }
            None => {
                let mut q = self.db.prepare(SELECT)?;
                Ok(q.query_map([], row)?.filter_map(Result::ok).collect())
            }
        }
    }

    /// The installed copy of a reference on a target (latest install wins).
    pub fn installed(&self, target: &str, reference: &str) -> Result<Option<TargetModel>> {
        Ok(self
            .target_models(Some(target))?
            .into_iter()
            .filter(|m| m.reference == reference)
            .max_by(|a, b| a.installed_at.cmp(&b.installed_at)))
    }

    pub fn remove_target_model(&self, target: &str, manifest_digest: &str) -> Result<()> {
        self.db.execute(
            "DELETE FROM target_models WHERE target=? AND manifest_digest=?",
            params![target, manifest_digest],
        )?;
        Ok(())
    }

    // --- API-managed targets -------------------------------------------------

    pub fn save_target(&self, t: &TargetConfig) -> Result<TargetConfig> {
        self.db.execute(
            "INSERT INTO targets(name,machine,model_dir,deploy_dir,unified_memory,created_at)
             VALUES(?,?,?,?,?,?)
             ON CONFLICT(name) DO UPDATE SET
               machine=excluded.machine, model_dir=excluded.model_dir,
               deploy_dir=excluded.deploy_dir, unified_memory=excluded.unified_memory",
            params![
                t.name,
                t.machine,
                t.model_dir,
                t.deploy_dir,
                t.unified_memory,
                Utc::now().to_rfc3339(),
            ],
        )?;
        let mut q = self.db.prepare(&format!("{SELECT_TARGET} WHERE name=?"))?;
        Ok(q.query_row([&t.name], row_target)?)
    }

    pub fn stored_targets(&self) -> Result<Vec<TargetConfig>> {
        let mut q = self.db.prepare(&format!("{SELECT_TARGET} ORDER BY name"))?;
        Ok(q.query_map([], row_target)?
            .filter_map(Result::ok)
            .collect())
    }

    pub fn stored_target(&self, name: &str) -> Result<Option<TargetConfig>> {
        let mut q = self.db.prepare(&format!("{SELECT_TARGET} WHERE name=?"))?;
        q.query_row([name], row_target)
            .optional()
            .map_err(Into::into)
    }

    pub fn delete_target(&self, name: &str) -> Result<bool> {
        let n = self
            .db
            .execute("DELETE FROM targets WHERE name=?", params![name])?;
        self.db
            .execute("DELETE FROM target_hardware WHERE target=?", params![name])?;
        Ok(n > 0)
    }

    // --- API-managed model/runner presets (JSON rows, merged over config) ----

    pub fn save_model_preset(&self, preset: &crate::config::ModelPreset) -> Result<()> {
        self.db.execute(
            "INSERT INTO model_presets(name,json) VALUES(?,?)
             ON CONFLICT(name) DO UPDATE SET json=excluded.json",
            params![preset.name, serde_json::to_string(preset)?],
        )?;
        Ok(())
    }

    pub fn model_presets(&self) -> Result<Vec<crate::config::ModelPreset>> {
        let mut q = self
            .db
            .prepare("SELECT json FROM model_presets ORDER BY name")?;
        Ok(q.query_map([], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect())
    }

    pub fn delete_model_preset(&self, name: &str) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM model_presets WHERE name=?", params![name])?
            > 0)
    }

    pub fn save_runner_preset(&self, preset: &crate::config::RunnerPreset) -> Result<()> {
        self.db.execute(
            "INSERT INTO runner_presets(name,json) VALUES(?,?)
             ON CONFLICT(name) DO UPDATE SET json=excluded.json",
            params![preset.name, serde_json::to_string(preset)?],
        )?;
        Ok(())
    }

    pub fn runner_presets(&self) -> Result<Vec<crate::config::RunnerPreset>> {
        let mut q = self
            .db
            .prepare("SELECT json FROM runner_presets ORDER BY name")?;
        Ok(q.query_map([], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect())
    }

    pub fn delete_runner_preset(&self, name: &str) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM runner_presets WHERE name=?", params![name])?
            > 0)
    }

    // --- deployment definitions ---------------------------------------------

    pub fn save_deploy_def(&self, d: &DeployDef) -> Result<DeployDef> {
        self.db.execute(
            "INSERT INTO deploy_defs(name,target,model,runner,options_json,api_port,created_at)
             VALUES(?,?,?,?,?,?,?)
             ON CONFLICT(name) DO UPDATE SET
               target=excluded.target, model=excluded.model, runner=excluded.runner,
               options_json=excluded.options_json, api_port=excluded.api_port",
            params![
                d.name,
                d.target,
                d.model,
                d.runner,
                d.options_json,
                d.api_port,
                Utc::now().to_rfc3339(),
            ],
        )?;
        self.deploy_def(&d.name)?.context("deploy def write failed")
    }

    pub fn deploy_defs(&self) -> Result<Vec<DeployDef>> {
        let mut q = self
            .db
            .prepare(&format!("{SELECT_DEPLOY_DEF} ORDER BY name"))?;
        Ok(q.query_map([], row_deploy_def)?
            .filter_map(Result::ok)
            .collect())
    }

    pub fn deploy_def(&self, name: &str) -> Result<Option<DeployDef>> {
        let mut q = self
            .db
            .prepare(&format!("{SELECT_DEPLOY_DEF} WHERE name=?"))?;
        q.query_row([name], row_deploy_def)
            .optional()
            .map_err(Into::into)
    }

    pub fn delete_deploy_def(&self, name: &str) -> Result<bool> {
        let n = self
            .db
            .execute("DELETE FROM deploy_defs WHERE name=?", params![name])?;
        Ok(n > 0)
    }

    // --- registries ----------------------------------------------------------

    pub fn save_registry(&self, name: &str, host: &str, insecure: bool) -> Result<Registry> {
        self.db.execute(
            "INSERT INTO registries(name,host,insecure,created_at) VALUES(?,?,?,?)
             ON CONFLICT(name) DO UPDATE SET host=excluded.host, insecure=excluded.insecure",
            params![name, host, insecure, Utc::now().to_rfc3339()],
        )?;
        let mut q = self
            .db
            .prepare("SELECT name,host,insecure,created_at FROM registries WHERE name=?")?;
        Ok(q.query_row([name], row_registry)?)
    }

    pub fn registry(&self, name: &str) -> Result<Option<Registry>> {
        self.db
            .query_row(
                "SELECT name,host,insecure,created_at FROM registries WHERE name=?",
                [name],
                row_registry,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn registry_for_host(&self, host: &str) -> Result<Option<Registry>> {
        self.db
            .query_row(
                "SELECT name,host,insecure,created_at FROM registries WHERE host=?",
                [host],
                row_registry,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn registries(&self) -> Result<Vec<Registry>> {
        let mut q = self
            .db
            .prepare("SELECT name,host,insecure,created_at FROM registries ORDER BY name")?;
        Ok(q.query_map([], row_registry)?
            .filter_map(Result::ok)
            .collect())
    }

    pub fn delete_registry(&self, name: &str) -> Result<bool> {
        let n = self
            .db
            .execute("DELETE FROM registries WHERE name=?", params![name])?;
        Ok(n > 0)
    }
}

const SELECT_DEPLOY: &str = "SELECT id,name,target,model,runner,overrides_json,compose_project,compose_path,api_port,model_path,status,error,created_at,stopped_at FROM deployments";

fn row_deploy(row: &rusqlite::Row<'_>) -> rusqlite::Result<Deployment> {
    let status: String = row.get(10)?;
    Ok(Deployment {
        id: row.get(0)?,
        name: row.get(1)?,
        target: row.get(2)?,
        model: row.get(3)?,
        runner: row.get(4)?,
        overrides_json: row.get(5)?,
        compose_project: row.get(6)?,
        compose_path: row.get(7)?,
        api_port: row.get(8)?,
        model_path: row.get(9)?,
        status: DeployStatus::parse(&status),
        error: row.get(11)?,
        created_at: row.get(12)?,
        stopped_at: row.get(13)?,
    })
}

const SELECT_PULL: &str = "SELECT id,reference,manifest_digest,target,model,status,layers_total,layers_done,total_bytes,done_bytes,current_layer,error,resumable,dest_dir,created_at,updated_at,finished_at FROM pull_jobs";

fn row_pull(row: &rusqlite::Row<'_>) -> rusqlite::Result<PullJob> {
    let status: String = row.get(5)?;
    Ok(PullJob {
        id: row.get(0)?,
        reference: row.get(1)?,
        manifest_digest: row.get(2)?,
        target: row.get(3)?,
        model: row.get(4)?,
        status: PullStatus::parse(&status),
        layers_total: row.get(6)?,
        layers_done: row.get(7)?,
        total_bytes: row.get(8)?,
        done_bytes: row.get(9)?,
        current_layer: row.get(10)?,
        error: row.get(11)?,
        resumable: row.get(12)?,
        dest_dir: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        finished_at: row.get(16)?,
    })
}

const SELECT_IMPORT: &str = "SELECT id,hf_repo,files_json,registry,repository,tag,status,total_bytes,done_bytes,error,created_at,updated_at,finished_at FROM import_jobs";

fn row_import(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImportJob> {
    let files_json: String = row.get(2)?;
    let status: String = row.get(6)?;
    Ok(ImportJob {
        id: row.get(0)?,
        hf_repo: row.get(1)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        registry: row.get(3)?,
        repository: row.get(4)?,
        tag: row.get(5)?,
        status: ImportStatus::parse(&status),
        total_bytes: row.get(7)?,
        done_bytes: row.get(8)?,
        error: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        finished_at: row.get(12)?,
    })
}

const SELECT_DEPLOY_DEF: &str =
    "SELECT name,target,model,runner,options_json,api_port,created_at FROM deploy_defs";

fn row_deploy_def(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeployDef> {
    Ok(DeployDef {
        name: row.get(0)?,
        target: row.get(1)?,
        model: row.get(2)?,
        runner: row.get(3)?,
        options_json: row.get(4)?,
        api_port: row.get(5)?,
        created_at: row.get(6)?,
    })
}

const SELECT_TARGET: &str = "SELECT name,machine,model_dir,deploy_dir,unified_memory FROM targets";

fn row_target(row: &rusqlite::Row<'_>) -> rusqlite::Result<TargetConfig> {
    Ok(TargetConfig {
        name: row.get(0)?,
        machine: row.get(1)?,
        model_dir: row.get(2)?,
        deploy_dir: row.get(3)?,
        unified_memory: row.get(4)?,
    })
}

fn row_registry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Registry> {
    Ok(Registry {
        name: row.get(0)?,
        host: row.get(1)?,
        insecure: row.get(2)?,
        created_at: row.get(3)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelFile, ResolvedModel};

    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("model.sqlite3")).unwrap();
        (temp, store)
    }

    fn deploy(id: &str, status: DeployStatus) -> Deployment {
        Deployment {
            id: id.into(),
            name: format!("dep-{id}"),
            target: "spark".into(),
            model: "qwen3".into(),
            runner: "llama-server".into(),
            overrides_json: "{}".into(),
            compose_project: format!("aciddog-model-{id}"),
            compose_path: format!("/var/lib/aciddog/model-runner/{id}/compose.yaml"),
            api_port: 8080,
            model_path: "/var/lib/aciddog/models/qwen3@sha256-abc".into(),
            status,
            error: None,
            created_at: Utc::now().to_rfc3339(),
            stopped_at: None,
        }
    }

    fn pull_job(id: &str, target: &str, reference: &str, status: PullStatus) -> PullJob {
        PullJob {
            id: id.into(),
            reference: reference.into(),
            manifest_digest: None,
            target: target.into(),
            model: "qwen3".into(),
            status,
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
        }
    }

    #[test]
    fn deployments_round_trip() {
        let (_t, s) = store();
        s.insert_deploy(&deploy("m1", DeployStatus::Pending))
            .unwrap();
        s.insert_deploy(&deploy("m2", DeployStatus::Stopped))
            .unwrap();
        let mut d = s.deploy("m1").unwrap().unwrap();
        assert_eq!(d.status, DeployStatus::Pending);
        d.status = DeployStatus::Running;
        s.update_deploy(&d).unwrap();
        assert_eq!(
            s.deploy("m1").unwrap().unwrap().status,
            DeployStatus::Running
        );
        // Lookup by name too.
        assert_eq!(s.deploy("dep-m1").unwrap().unwrap().id, "m1");
        assert_eq!(s.live_deploys().unwrap().len(), 1);
        assert_eq!(s.deploys().unwrap().len(), 2);
    }

    #[test]
    fn hardware_cache_upserts() {
        let (_t, s) = store();
        assert!(s.hardware("spark").unwrap().is_none());
        let hw = HardwareInfo {
            arch: crate::model::Arch::Aarch64,
            cpu_model: Some("Grace".into()),
            cpus: 20,
            ram_mb: 128 * 1024,
            gpus: vec![],
            unified_memory: true,
            disk_total_mb: 1024 * 1024,
            disk_free_mb: 512 * 1024,
            probed_at: Utc::now().to_rfc3339(),
        };
        s.set_hardware("spark", &hw).unwrap();
        s.set_hardware("spark", &hw).unwrap();
        let got = s.hardware("spark").unwrap().unwrap();
        assert_eq!(got.arch, crate::model::Arch::Aarch64);
        assert!(got.unified_memory);
    }

    #[test]
    fn pull_jobs_round_trip_and_dedup() {
        let (_t, s) = store();
        s.insert_pull(&pull_job("j1", "spark", "reg/m:1", PullStatus::Queued))
            .unwrap();
        // Second active pull for the same target+reference violates the index.
        assert!(
            s.insert_pull(&pull_job("j2", "spark", "reg/m:1", PullStatus::Queued))
                .is_err()
        );
        // But another target is fine.
        s.insert_pull(&pull_job("j3", "beast", "reg/m:1", PullStatus::Queued))
            .unwrap();
        let active = s.active_pull("spark", "reg/m:1").unwrap().unwrap();
        assert_eq!(active.id, "j1");
        let mut j = s.pull("j1").unwrap().unwrap();
        j.status = PullStatus::Ready;
        j.manifest_digest = Some("sha256:abc".into());
        s.update_pull(&j).unwrap();
        assert!(s.active_pull("spark", "reg/m:1").unwrap().is_none());
        // A fresh pull may start once the old one is terminal.
        s.insert_pull(&pull_job("j4", "spark", "reg/m:1", PullStatus::Queued))
            .unwrap();
        assert_eq!(s.pulls(Some("spark")).unwrap().len(), 2);
        assert_eq!(s.live_pulls().unwrap().len(), 2);
    }

    #[test]
    fn models_blobs_and_target_models() {
        let (_t, s) = store();
        let m = ResolvedModel {
            reference: "reg/m:1".into(),
            manifest_digest: "sha256:abc".into(),
            files: vec![ModelFile {
                digest: "sha256:def".into(),
                size: 10,
                filename: "model.gguf".into(),
                media_type: "application/octet-stream".into(),
            }],
            total_bytes: 10,
        };
        s.upsert_model(&m).unwrap();
        s.upsert_model(&m).unwrap();
        let got = s.resolved_model("sha256:abc").unwrap().unwrap();
        assert_eq!(got.files[0].filename, "model.gguf");
        s.set_blob("sha256:def", 10, false).unwrap();
        s.set_blob("sha256:def", 10, true).unwrap();
        s.set_target_model(&TargetModel {
            target: "spark".into(),
            manifest_digest: "sha256:abc".into(),
            reference: "reg/m:1".into(),
            dest_dir: "/models/m@sha256-abc".into(),
            installed_at: Utc::now().to_rfc3339(),
        })
        .unwrap();
        assert_eq!(
            s.installed("spark", "reg/m:1").unwrap().unwrap().dest_dir,
            "/models/m@sha256-abc"
        );
        assert!(s.installed("beast", "reg/m:1").unwrap().is_none());
        s.remove_target_model("spark", "sha256:abc").unwrap();
        assert!(s.installed("spark", "reg/m:1").unwrap().is_none());
    }

    #[test]
    fn targets_save_lookup_delete() {
        let (_t, s) = store();
        let spark = TargetConfig {
            name: "spark".into(),
            machine: "dgx".into(),
            model_dir: "/models".into(),
            deploy_dir: "/deploys".into(),
            unified_memory: Some(true),
        };
        let saved = s.save_target(&spark).unwrap();
        assert_eq!(saved.machine, "dgx");
        assert_eq!(saved.unified_memory, Some(true));
        // Upsert updates fields in place.
        let updated = s
            .save_target(&TargetConfig {
                unified_memory: None,
                machine: "dgx2".into(),
                ..spark.clone()
            })
            .unwrap();
        assert_eq!(updated.machine, "dgx2");
        assert_eq!(updated.unified_memory, None);
        assert_eq!(s.stored_targets().unwrap().len(), 1);
        assert!(s.stored_target("spark").unwrap().is_some());
        assert!(s.stored_target("nope").unwrap().is_none());
        // Delete drops the target and its probed hardware.
        s.set_hardware(
            "spark",
            &HardwareInfo {
                arch: crate::model::Arch::X86_64,
                cpu_model: None,
                cpus: 1,
                ram_mb: 1,
                gpus: vec![],
                unified_memory: false,
                disk_total_mb: 1,
                disk_free_mb: 1,
                probed_at: "t".into(),
            },
        )
        .unwrap();
        assert!(s.delete_target("spark").unwrap());
        assert!(!s.delete_target("spark").unwrap());
        assert!(s.hardware("spark").unwrap().is_none());
    }

    fn import_job(id: &str, status: ImportStatus, created_at: &str) -> ImportJob {
        ImportJob {
            id: id.into(),
            hf_repo: "acme/tiny".into(),
            files: vec!["model.gguf".into()],
            registry: "lan".into(),
            repository: "acme-tiny".into(),
            tag: "latest".into(),
            status,
            total_bytes: 0,
            done_bytes: 0,
            error: None,
            created_at: created_at.into(),
            updated_at: created_at.into(),
            finished_at: None,
        }
    }

    #[test]
    fn import_jobs_round_trip_and_prune() {
        let (_t, s) = store();
        s.insert_import(&import_job(
            "i1",
            ImportStatus::Queued,
            "2026-01-01T00:00:00Z",
        ))
        .unwrap();
        let mut j = s.import("i1").unwrap().unwrap();
        assert_eq!(j.status, ImportStatus::Queued);
        assert_eq!(j.files, vec!["model.gguf".to_string()]);
        j.status = ImportStatus::Downloading;
        j.done_bytes = 5;
        s.update_import(&j).unwrap();
        assert_eq!(s.live_imports().unwrap().len(), 1);
        j.status = ImportStatus::Ready;
        s.update_import(&j).unwrap();
        assert!(s.live_imports().unwrap().is_empty());
        // Prune: 60 terminal rows collapse to the newest 50 (live rows stay).
        for n in 0..60 {
            s.insert_import(&import_job(
                &format!("t{n:03}"),
                ImportStatus::Error,
                &format!("2026-01-02T00:{n:02}:00Z"),
            ))
            .unwrap();
        }
        s.insert_import(&import_job(
            "live",
            ImportStatus::Queued,
            "2026-01-03T00:00:00Z",
        ))
        .unwrap();
        let all = s.imports().unwrap();
        assert!(all.len() <= 51, "history not pruned: {}", all.len());
        assert_eq!(all[0].id, "live"); // newest first
        assert!(s.import("i1").unwrap().is_none(), "old terminal row kept");
        assert!(s.import("t059").unwrap().is_some(), "recent row pruned");
    }

    #[test]
    fn deploy_defs_round_trip() {
        let (_t, s) = store();
        let def = DeployDef {
            name: "qwen-vllm-spark".into(),
            target: "spark".into(),
            model: "qwen3".into(),
            runner: "vllm".into(),
            options_json: "{\"ctx\":\"8192\"}".into(),
            api_port: Some(9000),
            created_at: String::new(),
        };
        let saved = s.save_deploy_def(&def).unwrap();
        assert_eq!(saved.api_port, Some(9000));
        assert!(!saved.created_at.is_empty());
        // Upsert updates in place, preserving created_at.
        let updated = s
            .save_deploy_def(&DeployDef {
                api_port: None,
                runner: "llama".into(),
                ..def.clone()
            })
            .unwrap();
        assert_eq!(updated.runner, "llama");
        assert_eq!(updated.api_port, None);
        assert_eq!(updated.created_at, saved.created_at);
        assert_eq!(s.deploy_defs().unwrap().len(), 1);
        assert!(s.delete_deploy_def("qwen-vllm-spark").unwrap());
        assert!(!s.delete_deploy_def("qwen-vllm-spark").unwrap());
    }

    #[test]
    fn registries_upsert_list_delete() {
        let (_t, s) = store();
        let saved = s.save_registry("lan", "registry.local:5000", true).unwrap();
        assert_eq!(saved.host, "registry.local:5000");
        assert!(saved.insecure);
        // Upsert keeps the name unique and preserves created_at.
        let updated = s
            .save_registry("lan", "registry.local:5001", false)
            .unwrap();
        assert_eq!(updated.host, "registry.local:5001");
        assert!(!updated.insecure);
        assert_eq!(updated.created_at, saved.created_at);
        s.save_registry("hub", "ghcr.io", false).unwrap();
        let all = s.registries().unwrap();
        assert_eq!(
            all.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["hub", "lan"]
        );
        assert_eq!(
            s.registry_for_host("registry.local:5001")
                .unwrap()
                .unwrap()
                .name,
            "lan"
        );
        assert!(s.registry_for_host("nowhere.example").unwrap().is_none());
        assert!(s.delete_registry("lan").unwrap());
        assert!(!s.delete_registry("lan").unwrap());
        assert_eq!(s.registries().unwrap().len(), 1);
    }
}
