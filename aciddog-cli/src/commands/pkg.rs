use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::cli::{PkgCmd, PkgHarnessCmd, PkgRepoCmd, PkgTargetArgs};
use crate::client::Ctx;
use crate::commands::{emit, pkgdraft};
use crate::output::{print_table, str_field};

/// Serialize the deploy target flat into a body/query, exactly like the
/// frontend's `targetParams` (scope + workspace_root/harness/account).
fn target_fields(t: &PkgTargetArgs) -> Vec<(&'static str, String)> {
    let mut out = vec![("scope", t.scope.clone())];
    if let Some(w) = &t.workspace_root {
        out.push(("workspace_root", w.clone()));
    }
    if let Some(h) = &t.sub_harness {
        out.push(("harness", h.clone()));
    }
    if let Some(a) = &t.sub_account {
        out.push(("account", a.clone()));
    }
    out
}

fn with_target(mut body: Map<String, Value>, t: &PkgTargetArgs) -> Value {
    for (k, v) in target_fields(t) {
        body.insert(k.to_string(), Value::String(v));
    }
    Value::Object(body)
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// Harness install/update are background jobs on the bridge ({job} comes
/// back at once; the work runs for minutes). Poll until the job settles and
/// return the classic `{output}` shape. An older bridge answers `{output}`
/// directly — pass that through.
async fn await_harness_job(ctx: &Ctx, v: Value) -> Result<Value> {
    let Some(job_id) = v["job"].as_str().map(str::to_owned) else {
        return Ok(v);
    };
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let job = ctx
            .client
            .get("/api/pkg/harness/job", &[("id", job_id.clone())])
            .await?;
        match job["status"].as_str() {
            Some("done") => return Ok(json!({"output": job["output"]})),
            Some("error") => {
                anyhow::bail!("{}", job["error"].as_str().unwrap_or("harness job failed"))
            }
            _ => {}
        }
    }
}

pub async fn run(ctx: &Ctx, cmd: PkgCmd) -> Result<()> {
    match cmd {
        PkgCmd::Harness(cmd) => harness(ctx, cmd).await?,
        PkgCmd::Repo(cmd) => repo(ctx, cmd).await?,
        PkgCmd::List { target } => {
            let query: Vec<(&str, String)> = target_fields(&target);
            let v = ctx.client.get("/api/pkg/packages", &query).await?;
            emit(ctx, &v);
        }
        PkgCmd::Available { search } => {
            let mut query = Vec::new();
            if let Some(s) = search {
                query.push(("search", s));
            }
            let v = ctx.client.get("/api/pkg/available", &query).await?;
            emit(ctx, &v);
        }
        PkgCmd::Info { package } => {
            let v = ctx
                .client
                .get("/api/pkg/info", &[("package", package)])
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Install {
            package,
            target,
            harnesses,
            no_deploy,
        } => {
            let body = obj(json!({
                "package": package,
                "harnesses": harnesses,
                "no_deploy": no_deploy,
            }));
            let v = ctx
                .client
                .post_slow("/api/pkg/install", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Rm {
            package,
            target,
            keep_files,
        } => {
            let body = obj(json!({"package": package, "keep_files": keep_files}));
            let v = ctx
                .client
                .post_slow("/api/pkg/remove", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Update { packages, target } => {
            let body = obj(json!({"packages": packages}));
            let v = ctx
                .client
                .post_slow("/api/pkg/update", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Deploy {
            packages,
            target,
            harnesses,
            force,
        } => {
            let body = obj(json!({"packages": packages, "harnesses": harnesses, "force": force}));
            let v = ctx
                .client
                .post_slow("/api/pkg/deploy", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Undeploy {
            packages,
            target,
            harnesses,
            force,
        } => {
            let body = obj(json!({"packages": packages, "harnesses": harnesses, "force": force}));
            let v = ctx
                .client
                .post_slow("/api/pkg/undeploy", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Subs => {
            let v = ctx.client.get("/api/pkg/subs", &[]).await?;
            emit(ctx, &v);
        }
        PkgCmd::Status { target } => {
            let query: Vec<(&str, String)> = target_fields(&target);
            let v = ctx.client.get("/api/pkg/status", &query).await?;
            emit(ctx, &v);
        }
        PkgCmd::Promote {
            package,
            target,
            bump,
            message,
            credential,
        } => {
            let mut body = obj(json!({"package": package}));
            if let Some(b) = bump {
                body.insert("bump".into(), Value::String(b));
            }
            if let Some(m) = message {
                body.insert("message".into(), Value::String(m));
            }
            if let Some(c) = credential {
                body.insert("credential".into(), Value::String(c));
            }
            let v = ctx
                .client
                .post_slow("/api/pkg/promote", with_target(body, &target))
                .await?;
            emit(ctx, &v);
        }
        PkgCmd::Draft(cmd) => pkgdraft::run(ctx, cmd).await?,
    }
    Ok(())
}

async fn harness(ctx: &Ctx, cmd: PkgHarnessCmd) -> Result<()> {
    match cmd {
        PkgHarnessCmd::List { refresh } => {
            let query: Vec<(&str, String)> = if refresh {
                vec![("refresh", "true".into())]
            } else {
                vec![]
            };
            let v = ctx.client.get("/api/pkg/harnesses", &query).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let list = v
                    .get("harnesses")
                    .and_then(|h| h.as_array())
                    .unwrap_or(&empty);
                let rows: Vec<Vec<String>> = list
                    .iter()
                    .map(|h| {
                        vec![
                            str_field(h, "name"),
                            str_field(h, "installed"),
                            str_field(h, "version"),
                        ]
                    })
                    .collect();
                print_table(&["HARNESS", "INSTALLED", "VERSION"], &rows);
            }
        }
        PkgHarnessCmd::Install { harness } => {
            let v = ctx
                .client
                .post_slow("/api/pkg/harness/install", json!({"harness": harness}))
                .await?;
            let v = await_harness_job(ctx, v).await?;
            emit(ctx, &v);
        }
        PkgHarnessCmd::Update { harnesses } => {
            let v = ctx
                .client
                .post_slow("/api/pkg/harness/update", json!({"harnesses": harnesses}))
                .await?;
            let v = await_harness_job(ctx, v).await?;
            emit(ctx, &v);
        }
        PkgHarnessCmd::DiscoverTools { harness } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/pkg/harness/discover_tools",
                    json!({"harness": harness}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn repo(ctx: &Ctx, cmd: PkgRepoCmd) -> Result<()> {
    match cmd {
        PkgRepoCmd::List => {
            let v = ctx.client.get("/api/pkg/repos", &[]).await?;
            emit(ctx, &v);
        }
        PkgRepoCmd::Add {
            url,
            name,
            credential,
        } => {
            let mut body = json!({"url": url});
            let o = body.as_object_mut().unwrap();
            if let Some(n) = name {
                o.insert("name".into(), Value::String(n));
            }
            if let Some(c) = credential {
                o.insert("credential".into(), Value::String(c));
            }
            let v = ctx.client.post_slow("/api/pkg/repo/add", body).await?;
            emit(ctx, &v);
        }
        PkgRepoCmd::Rm { name } => {
            let v = ctx
                .client
                .post_slow("/api/pkg/repo/remove", json!({"name": name}))
                .await?;
            emit(ctx, &v);
        }
        PkgRepoCmd::Refresh => {
            let v = ctx
                .client
                .post_slow("/api/pkg/repo/refresh", json!({}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
