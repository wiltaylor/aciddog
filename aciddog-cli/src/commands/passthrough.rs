use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{EnvCmd, ModelCmd, RemoteCmd};
use crate::client::Ctx;
use crate::commands::{emit, json_params};

/// Bridge-allowlisted env daemon admin methods (mirrors env_control.rs).
const ENV_METHODS: &[&str] = &[
    "info",
    "template.list",
    "host.list",
    "env.list",
    "env.destroy",
];

/// Bridge-allowlisted model daemon admin methods (mirrors model_control.rs).
const MODEL_METHODS: &[&str] = &[
    "info",
    "target.list",
    "target.probe",
    "target.save",
    "target.delete",
    "runner.list",
    "runner.save",
    "runner.delete",
    "model.list",
    "model.save",
    "model.delete",
    "model.installed",
    "model.gc",
    "regcred.save",
    "regcred.list",
    "regcred.delete",
    "regcred.assign",
    "registry.save",
    "registry.list",
    "registry.delete",
    "registry.catalog",
    "registry.tags",
    "registry.files",
    "registry.runner_manifest",
    "import.hf_search",
    "import.hf_files",
    "import.start",
    "import.list",
    "import.cancel",
    "pull.start",
    "pull.list",
    "pull.get",
    "pull.cancel",
    "pull.retry",
    "deploydef.save",
    "deploydef.list",
    "deploydef.delete",
    "deploydef.activate",
    "deploydef.deactivate",
    "deploy.create",
    "deploy.list",
    "deploy.status",
    "deploy.logs",
    "deploy.destroy",
];

/// Bridge-allowlisted remote-control admin methods (mirrors remote_control.rs).
const REMOTE_METHODS: &[&str] = &[
    "info",
    "pair.create",
    "pair.approve",
    "machine.list",
    "machine.connect",
    "machine.probe_ssh",
    "machine.add_ssh",
    "machine.delete",
    "transcript.list",
    "transcript.read",
    "transcript.delete",
];

async fn call(ctx: &Ctx, path: &str, allow: &[&str], method: &str, params: Value) -> Result<Value> {
    if !allow.contains(&method) {
        anyhow::bail!(
            "method {method:?} is not allowed through the bridge; allowed: {}",
            allow.join(", ")
        );
    }
    ctx.client
        .post(path, json!({"method": method, "params": params}))
        .await
}

pub async fn env(ctx: &Ctx, cmd: EnvCmd) -> Result<()> {
    let path = "/api/env/call";
    let v = match cmd {
        EnvCmd::Call { method, params } => {
            call(
                ctx,
                path,
                ENV_METHODS,
                &method,
                json_params(params.as_deref())?,
            )
            .await?
        }
        EnvCmd::Info => call(ctx, path, ENV_METHODS, "info", json!({})).await?,
        EnvCmd::Templates => call(ctx, path, ENV_METHODS, "template.list", json!({})).await?,
        EnvCmd::Hosts => call(ctx, path, ENV_METHODS, "host.list", json!({})).await?,
        EnvCmd::List => call(ctx, path, ENV_METHODS, "env.list", json!({})).await?,
        EnvCmd::Destroy { env } => {
            call(ctx, path, ENV_METHODS, "env.destroy", json!({"env": env})).await?
        }
    };
    emit(ctx, &v);
    Ok(())
}

pub async fn model(ctx: &Ctx, cmd: ModelCmd) -> Result<()> {
    let path = "/api/model/call";
    let c = |method: &'static str, params: Value| call(ctx, path, MODEL_METHODS, method, params);
    let v = match cmd {
        ModelCmd::Call { method, params } => {
            call(
                ctx,
                path,
                MODEL_METHODS,
                &method,
                json_params(params.as_deref())?,
            )
            .await?
        }
        ModelCmd::Targets => c("target.list", json!({})).await?,
        ModelCmd::Registries => c("registry.list", json!({})).await?,
        ModelCmd::RegistrySave {
            name,
            host,
            insecure,
        } => {
            c(
                "registry.save",
                json!({"name": name, "host": host, "insecure": insecure}),
            )
            .await?
        }
        ModelCmd::RegistryRm { name } => c("registry.delete", json!({"name": name})).await?,
        ModelCmd::RegistryCatalog {
            registry,
            q,
            prefix,
        } => {
            let mut params = json!({"registry": registry});
            if let Some(q) = q {
                params["q"] = json!(q);
            }
            if let Some(prefix) = prefix {
                params["prefix"] = json!(prefix);
            }
            c("registry.catalog", params).await?
        }
        ModelCmd::RegistryTags {
            registry,
            repository,
        } => {
            c(
                "registry.tags",
                json!({"registry": registry, "repository": repository}),
            )
            .await?
        }
        ModelCmd::RegistryFiles {
            registry,
            repository,
            tag,
        } => {
            c(
                "registry.files",
                json!({"registry": registry, "repository": repository, "tag": tag}),
            )
            .await?
        }
        ModelCmd::RunnerManifest {
            registry,
            repository,
            tag,
        } => {
            c(
                "registry.runner_manifest",
                json!({"registry": registry, "repository": repository, "tag": tag}),
            )
            .await?
        }
        ModelCmd::HfSearch { q } => c("import.hf_search", json!({"q": q})).await?,
        ModelCmd::HfFiles { repo } => c("import.hf_files", json!({"repo": repo})).await?,
        ModelCmd::HfImport {
            registry,
            hf_repo,
            file,
            repository,
            tag,
        } => {
            c(
                "import.start",
                json!({
                    "registry": registry, "hf_repo": hf_repo, "files": file,
                    "repository": repository, "tag": tag,
                }),
            )
            .await?
        }
        ModelCmd::Imports => c("import.list", json!({})).await?,
        ModelCmd::ImportCancel { id } => c("import.cancel", json!({"import": id})).await?,
        ModelCmd::Probe { target } => c("target.probe", json!({"target": target})).await?,
        ModelCmd::TargetSave {
            name,
            machine,
            model_dir,
            deploy_dir,
            unified_memory,
        } => {
            let mut params = json!({
                "name": name, "machine": machine,
                "model_dir": model_dir, "deploy_dir": deploy_dir,
            });
            if let Some(v) = unified_memory {
                params["unified_memory"] = json!(v);
            }
            c("target.save", params).await?
        }
        ModelCmd::TargetRm { name } => c("target.delete", json!({"name": name})).await?,
        ModelCmd::Runners => c("runner.list", json!({})).await?,
        ModelCmd::Models => c("model.list", json!({})).await?,
        ModelCmd::ModelSave {
            name,
            reference,
            file,
            context,
            quant,
            family,
        } => {
            c(
                "model.save",
                json!({"name": name, "reference": reference, "file": file,
                       "context": context, "quant": quant, "family": family}),
            )
            .await?
        }
        ModelCmd::ModelRm { name } => c("model.delete", json!({"name": name})).await?,
        ModelCmd::RunnerSave {
            name,
            image,
            image_aarch64,
            port,
            args,
            env,
            gpus,
            shm_size,
            options_json,
        } => {
            let options: Value = match options_json {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| anyhow::anyhow!("--options-json: {e}"))?,
                None => json!([]),
            };
            c(
                "runner.save",
                json!({"name": name, "image": image, "image_aarch64": image_aarch64,
                       "port": port, "args": args, "env": env, "gpus": gpus,
                       "shm_size": shm_size, "options": options}),
            )
            .await?
        }
        ModelCmd::RunnerRm { name } => c("runner.delete", json!({"name": name})).await?,
        ModelCmd::Installed { target } => c("model.installed", json!({"target": target})).await?,
        ModelCmd::Pulls { target } => c("pull.list", json!({"target": target})).await?,
        ModelCmd::Pull { target, model } => {
            c("pull.start", json!({"target": target, "model": model})).await?
        }
        ModelCmd::PullCancel { pull } => c("pull.cancel", json!({"pull": pull})).await?,
        ModelCmd::PullRetry { pull } => c("pull.retry", json!({"pull": pull})).await?,
        ModelCmd::Deploys => c("deploy.list", json!({})).await?,
        ModelCmd::DeployDefs => c("deploydef.list", json!({})).await?,
        ModelCmd::DeployDefSave {
            name,
            target,
            model,
            runner,
            options,
            port,
        } => {
            let mut opts = serde_json::Map::new();
            for pair in options {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--set takes key=value pairs, got {pair:?}"))?;
                opts.insert(key.to_string(), json!(value));
            }
            let mut params = json!({
                "name": name, "target": target, "model": model, "runner": runner,
                "options": Value::Object(opts),
            });
            if let Some(port) = port {
                params["port"] = json!(port);
            }
            c("deploydef.save", params).await?
        }
        ModelCmd::DeployDefRm { name } => c("deploydef.delete", json!({"name": name})).await?,
        ModelCmd::Activate { name } => c("deploydef.activate", json!({"name": name})).await?,
        ModelCmd::Deactivate { name } => c("deploydef.deactivate", json!({"name": name})).await?,
        ModelCmd::Deploy {
            target,
            model,
            runner,
            name,
            options,
            port,
        } => {
            let mut opts = serde_json::Map::new();
            for pair in options {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--set takes key=value pairs, got {pair:?}"))?;
                opts.insert(key.to_string(), json!(value));
            }
            let mut params = json!({
                "target": target, "model": model, "runner": runner,
                "options": Value::Object(opts),
            });
            if let Some(name) = name {
                params["name"] = json!(name);
            }
            if let Some(port) = port {
                params["port"] = json!(port);
            }
            c("deploy.create", params).await?
        }
        ModelCmd::Status { deploy } => c("deploy.status", json!({"deploy": deploy})).await?,
        ModelCmd::Logs { deploy, tail } => {
            c("deploy.logs", json!({"deploy": deploy, "tail": tail})).await?
        }
        ModelCmd::Destroy { deploy } => c("deploy.destroy", json!({"deploy": deploy})).await?,
        ModelCmd::Gc { target } => c("model.gc", json!({"target": target})).await?,
    };
    emit(ctx, &v);
    Ok(())
}

pub async fn remote(ctx: &Ctx, cmd: RemoteCmd) -> Result<()> {
    let path = "/api/remote-control/call";
    let v = match cmd {
        RemoteCmd::Call { method, params } => {
            call(
                ctx,
                path,
                REMOTE_METHODS,
                &method,
                json_params(params.as_deref())?,
            )
            .await?
        }
        RemoteCmd::Info => call(ctx, path, REMOTE_METHODS, "info", json!({})).await?,
        RemoteCmd::Machines => call(ctx, path, REMOTE_METHODS, "machine.list", json!({})).await?,
        RemoteCmd::Transcripts => {
            call(ctx, path, REMOTE_METHODS, "transcript.list", json!({})).await?
        }
        RemoteCmd::TranscriptRead { id } => {
            call(
                ctx,
                path,
                REMOTE_METHODS,
                "transcript.read",
                json!({"id": id}),
            )
            .await?
        }
        RemoteCmd::TranscriptRm { id } => {
            call(
                ctx,
                path,
                REMOTE_METHODS,
                "transcript.delete",
                json!({"id": id}),
            )
            .await?
        }
        RemoteCmd::MachineRm { machine } => {
            call(
                ctx,
                path,
                REMOTE_METHODS,
                "machine.delete",
                json!({"machine": machine}),
            )
            .await?
        }
    };
    emit(ctx, &v);
    Ok(())
}
