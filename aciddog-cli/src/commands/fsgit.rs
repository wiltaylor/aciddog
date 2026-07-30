use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::cli::{FsCmd, GitCmd, GitcredCmd, RepoCmd, WorktreeCmd};
use crate::client::Ctx;
use crate::commands::{emit, from_content, ws_id};
use crate::output::{print_table, str_field};

pub async fn fs(ctx: &Ctx, cmd: FsCmd) -> Result<()> {
    match cmd {
        FsCmd::Ls { path } => {
            let v = ctx.client.get("/api/fs/list", &[("path", path)]).await?;
            emit(ctx, &v);
        }
        FsCmd::Cat { path } => {
            let v = ctx.client.get("/api/fs/read", &[("path", path)]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "content"));
            }
        }
        FsCmd::Write {
            path,
            content,
            from,
        } => {
            let content = match (content, from) {
                (Some(c), None) => c,
                (None, Some(f)) => from_content(&f)?,
                _ => anyhow::bail!("pass exactly one of --content or --from"),
            };
            let v = ctx
                .client
                .post("/api/fs/write", json!({"path": path, "content": content}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn git(ctx: &Ctx, cmd: GitCmd) -> Result<()> {
    match cmd {
        GitCmd::Status { dir } => {
            let v = ctx.client.get("/api/git/status", &[("dir", dir)]).await?;
            emit(ctx, &v);
        }
        GitCmd::Diff { dir, path } => {
            let v = ctx
                .client
                .get("/api/git/diff", &[("dir", dir), ("path", path)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "diff"));
            }
        }
        GitCmd::BranchStatus { dir } => {
            let v = ctx
                .client
                .get("/api/git/branch_status", &[("dir", dir)])
                .await?;
            emit(ctx, &v);
        }
        GitCmd::BranchDiff { dir, path } => {
            let v = ctx
                .client
                .get("/api/git/branch_diff", &[("dir", dir), ("path", path)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "diff"));
            }
        }
    }
    Ok(())
}

pub async fn repo(ctx: &Ctx, cmd: RepoCmd) -> Result<()> {
    match cmd {
        RepoCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/repo/list", &[("workspace_id", id)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let repos = v.get("repos").and_then(|r| r.as_array()).unwrap_or(&empty);
                let rows: Vec<Vec<String>> = repos
                    .iter()
                    .map(|r| {
                        vec![
                            str_field(r, "name"),
                            str_field(r, "url"),
                            str_field(r, "credential"),
                        ]
                    })
                    .collect();
                print_table(&["NAME", "URL", "CREDENTIAL"], &rows);
            }
        }
        RepoCmd::Add {
            url,
            ws,
            name,
            credential,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace_id": id, "url": url});
            let obj = body.as_object_mut().unwrap();
            if let Some(n) = name {
                obj.insert("name".into(), Value::String(n));
            }
            if let Some(c) = credential {
                obj.insert("credential".into(), Value::String(c));
            }
            let v = ctx.client.post_slow("/api/repo/add", body).await?;
            emit(ctx, &v);
        }
        RepoCmd::Rm {
            name,
            ws,
            delete_files,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/repo/remove",
                    json!({"workspace_id": id, "name": name, "delete_files": delete_files}),
                )
                .await?;
            emit(ctx, &v);
        }
        RepoCmd::Info { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/repo/info", &[("workspace_id", id), ("name", name)])
                .await?;
            emit(ctx, &v);
        }
        RepoCmd::Fetch { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post_slow("/api/repo/fetch", json!({"workspace_id": id, "name": name}))
                .await?;
            emit(ctx, &v);
        }
        RepoCmd::Pull { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post_slow("/api/repo/pull", json!({"workspace_id": id, "name": name}))
                .await?;
            emit(ctx, &v);
        }
        RepoCmd::Worktree(cmd) => worktree(ctx, cmd).await?,
    }
    Ok(())
}

async fn worktree(ctx: &Ctx, cmd: WorktreeCmd) -> Result<()> {
    match cmd {
        WorktreeCmd::Add { repo, name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/repo/worktree/create",
                    json!({"workspace_id": id, "repo": repo, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        WorktreeCmd::Rm {
            repo,
            name,
            ws,
            force,
            delete_branch,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/repo/worktree/delete",
                    json!({
                        "workspace_id": id,
                        "repo": repo,
                        "name": name,
                        "force": force,
                        "delete_branch": delete_branch,
                    }),
                )
                .await?;
            emit(ctx, &v);
        }
        WorktreeCmd::Sweep { repo, ws, dry_run } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post_slow(
                    "/api/repo/worktree/sweep",
                    json!({"workspace_id": id, "repo": repo, "dry_run": dry_run}),
                )
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print_sweep(&v, dry_run);
            }
        }
    }
    Ok(())
}

/// The sweep report as a human reads it: what went, what a human has to look
/// at, and what was left alone and why.
fn print_sweep(v: &Value, dry_run: bool) {
    let empty = Vec::new();
    let rows = |key: &str| {
        v.get(key)
            .and_then(|r| r.as_array())
            .unwrap_or(&empty)
            .clone()
    };
    if dry_run {
        println!("dry run — nothing was changed");
    }
    let reaped = rows("reaped");
    let unsafe_ = rows("unsafe");
    let skipped = rows("skipped");
    println!(
        "{} worktree(s) {}, {} needing a human, {} left alone",
        reaped.len(),
        if dry_run { "would be reaped" } else { "reaped" },
        unsafe_.len(),
        skipped.len()
    );
    if !reaped.is_empty() {
        println!();
        print_table(
            &["REAPED", "BRANCH", "TIP", "BRANCH DELETED"],
            &reaped
                .iter()
                .map(|r| {
                    vec![
                        str_field(r, "name"),
                        str_field(r, "branch"),
                        str_field(r, "head"),
                        str_field(r, "branch_deleted"),
                    ]
                })
                .collect::<Vec<_>>(),
        );
    }
    if !unsafe_.is_empty() {
        println!();
        print_table(
            &["UNSAFE", "BRANCH", "REASON", "CARD"],
            &unsafe_
                .iter()
                .map(|r| {
                    vec![
                        str_field(r, "name"),
                        str_field(r, "branch"),
                        str_field(r, "reason"),
                        str_field(r, "card"),
                    ]
                })
                .collect::<Vec<_>>(),
        );
    }
    if !skipped.is_empty() {
        println!();
        print_table(
            &["SKIPPED", "REASON"],
            &skipped
                .iter()
                .map(|r| vec![str_field(r, "name"), str_field(r, "reason")])
                .collect::<Vec<_>>(),
        );
    }
}

pub async fn gitcred(ctx: &Ctx, cmd: GitcredCmd) -> Result<()> {
    match cmd {
        GitcredCmd::List => {
            let v = ctx.client.get("/api/gitcred/list", &[]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let creds = v
                    .get("credentials")
                    .and_then(|c| c.as_array())
                    .unwrap_or(&empty);
                let rows: Vec<Vec<String>> = creds
                    .iter()
                    .map(|c| {
                        vec![
                            str_field(c, "name"),
                            str_field(c, "kind"),
                            str_field(c, "username"),
                            str_field(c, "label"),
                        ]
                    })
                    .collect();
                print_table(&["NAME", "KIND", "USERNAME", "LABEL"], &rows);
            }
        }
        GitcredCmd::Save {
            name,
            kind,
            username,
            label,
            secret_file,
            secret_stdin,
        } => {
            // The secret travels body-only — never argv.
            let secret = match (secret_file, secret_stdin) {
                (Some(f), false) => {
                    std::fs::read_to_string(&f).with_context(|| format!("failed to read {f}"))?
                }
                (None, true) => {
                    let mut buf = String::new();
                    use std::io::Read;
                    std::io::stdin().read_to_string(&mut buf)?;
                    buf
                }
                _ => anyhow::bail!("pass exactly one of --secret-file or --secret-stdin"),
            };
            let secret = secret.trim_end_matches('\n').to_string();
            let mut body = json!({"name": name, "kind": kind, "secret": secret});
            let obj = body.as_object_mut().unwrap();
            if let Some(u) = username {
                obj.insert("username".into(), Value::String(u));
            }
            if let Some(l) = label {
                obj.insert("label".into(), Value::String(l));
            }
            let v = ctx.client.post("/api/gitcred/save", body).await?;
            emit(ctx, &v);
        }
        GitcredCmd::Rm { name } => {
            let v = ctx
                .client
                .post("/api/gitcred/delete", json!({"name": name}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
