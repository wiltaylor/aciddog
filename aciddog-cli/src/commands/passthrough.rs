use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::RemoteCmd;
use crate::client::Ctx;
use crate::commands::{emit, json_params};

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
