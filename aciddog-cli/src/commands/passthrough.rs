use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{EnvCmd, RemoteCmd};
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
