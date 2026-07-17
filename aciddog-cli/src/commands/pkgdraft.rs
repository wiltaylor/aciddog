use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{PkgDraftCmd, PkgDraftItemCmd, PkgDraftPackageCmd, PkgDraftSkillCmd};
use crate::client::Ctx;
use crate::commands::{emit, from_content};
use crate::output::str_field;

pub async fn run(ctx: &Ctx, cmd: PkgDraftCmd) -> Result<()> {
    match cmd {
        PkgDraftCmd::Repos => {
            let v = ctx.client.get("/api/pkg/draft/repos", &[]).await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::GithubOwners { credential } => {
            let v = ctx
                .client
                .get(
                    "/api/pkg/draft/github/owners",
                    &[("credential", credential)],
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Connect {
            name,
            url,
            github,
            owner,
            private,
            description,
            credential,
        } => {
            let mode = if github { "github" } else { "connect" };
            if !github && url.is_none() {
                anyhow::bail!("pass --url <repo-url>, or --github --owner <owner>");
            }
            let mut body = json!({"mode": mode, "name": name});
            let o = body.as_object_mut().unwrap();
            if let Some(u) = url {
                o.insert("url".into(), Value::String(u));
            }
            if let Some(ow) = owner {
                o.insert("owner".into(), Value::String(ow));
            }
            if private {
                o.insert("private".into(), Value::Bool(true));
            }
            if let Some(d) = description {
                o.insert("description".into(), Value::String(d));
            }
            if let Some(c) = credential {
                o.insert("credential".into(), Value::String(c));
            }
            let v = ctx.client.post_slow("/api/pkg/draft/repo", body).await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Ensure { repo } => {
            let v = ctx
                .client
                .post_slow("/api/pkg/draft/ensure", json!({"repo": repo}))
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Reset { repo } => {
            let v = ctx
                .client
                .post_slow("/api/pkg/draft/reset", json!({"repo": repo}))
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Tree { repo } => {
            let v = ctx
                .client
                .get("/api/pkg/draft/tree", &[("repo", repo)])
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Cat { repo, path } => {
            let v = ctx
                .client
                .get("/api/pkg/draft/file", &[("repo", repo), ("path", path)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "content"));
            }
        }
        PkgDraftCmd::Write { repo, path, from } => {
            let content = from_content(&from)?;
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/file",
                    json!({"repo": repo, "path": path, "content": content}),
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Rm { repo, path } => {
            let v = ctx
                .client
                .post("/api/pkg/draft/delete", json!({"repo": repo, "path": path}))
                .await?;
            emit(ctx, &v);
        }
        PkgDraftCmd::Package(cmd) => package(ctx, cmd).await?,
        PkgDraftCmd::Item(cmd) => item(ctx, cmd).await?,
        PkgDraftCmd::Skill(cmd) => skill(ctx, cmd).await?,
        PkgDraftCmd::Push {
            repo,
            message,
            bump,
        } => {
            let mut body = json!({"repo": repo, "message": message});
            if let Some(b) = bump {
                body.as_object_mut()
                    .unwrap()
                    .insert("bump".into(), Value::String(b));
            }
            let v = ctx.client.post_slow("/api/pkg/draft/push", body).await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn package(ctx: &Ctx, cmd: PkgDraftPackageCmd) -> Result<()> {
    match cmd {
        PkgDraftPackageCmd::New { repo, name } => {
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/package/new",
                    json!({"repo": repo, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftPackageCmd::Save {
            repo,
            package,
            description,
            license,
        } => {
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/package",
                    json!({
                        "repo": repo,
                        "package": package,
                        "description": description,
                        "license": license,
                    }),
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftPackageCmd::Rm { repo, package } => {
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/package/delete",
                    json!({"repo": repo, "package": package}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn item(ctx: &Ctx, cmd: PkgDraftItemCmd) -> Result<()> {
    match cmd {
        PkgDraftItemCmd::Add {
            repo,
            package,
            kind,
            name,
            event,
            scope,
        } => {
            let mut body = json!({"repo": repo, "package": package, "kind": kind, "name": name});
            let o = body.as_object_mut().unwrap();
            if let Some(e) = event {
                o.insert("event".into(), Value::String(e));
            }
            if let Some(s) = scope {
                o.insert("scope".into(), Value::String(s));
            }
            let v = ctx.client.post("/api/pkg/draft/item/add", body).await?;
            emit(ctx, &v);
        }
        PkgDraftItemCmd::Cat {
            repo,
            package,
            kind,
            name,
            scope,
        } => {
            let mut query = vec![
                ("repo", repo),
                ("package", package),
                ("kind", kind),
                ("name", name),
            ];
            if let Some(s) = scope {
                query.push(("scope", s));
            }
            let v = ctx.client.get("/api/pkg/draft/item", &query).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "content"));
            }
        }
        PkgDraftItemCmd::Save {
            repo,
            package,
            kind,
            name,
            from,
            scope,
            event,
        } => {
            let content = from_content(&from)?;
            let mut body = json!({
                "repo": repo,
                "package": package,
                "kind": kind,
                "name": name,
                "content": content,
            });
            let o = body.as_object_mut().unwrap();
            if let Some(s) = scope {
                o.insert("scope".into(), Value::String(s));
            }
            if let Some(e) = event {
                o.insert("event".into(), Value::String(e));
            }
            let v = ctx.client.post("/api/pkg/draft/item", body).await?;
            emit(ctx, &v);
        }
        PkgDraftItemCmd::Rm {
            repo,
            package,
            kind,
            name,
            scope,
        } => {
            let mut body = json!({"repo": repo, "package": package, "kind": kind, "name": name});
            if let Some(s) = scope {
                body.as_object_mut()
                    .unwrap()
                    .insert("scope".into(), Value::String(s));
            }
            let v = ctx.client.post("/api/pkg/draft/item/delete", body).await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn skill(ctx: &Ctx, cmd: PkgDraftSkillCmd) -> Result<()> {
    match cmd {
        PkgDraftSkillCmd::Tree {
            repo,
            package,
            skill,
        } => {
            let v = ctx
                .client
                .get(
                    "/api/pkg/draft/skill/tree",
                    &[("repo", repo), ("package", package), ("name", skill)],
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftSkillCmd::Cat {
            repo,
            package,
            skill,
            path,
        } => {
            let v = ctx
                .client
                .get(
                    "/api/pkg/draft/skill/file",
                    &[
                        ("repo", repo),
                        ("package", package),
                        ("name", skill),
                        ("path", path),
                    ],
                )
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "content"));
            }
        }
        PkgDraftSkillCmd::Save {
            repo,
            package,
            skill,
            path,
            from,
        } => {
            let content = from_content(&from)?;
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/skill/file",
                    json!({
                        "repo": repo,
                        "package": package,
                        "name": skill,
                        "path": path,
                        "content": content,
                    }),
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftSkillCmd::Mkdir {
            repo,
            package,
            skill,
            path,
        } => {
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/skill/folder",
                    json!({"repo": repo, "package": package, "name": skill, "path": path}),
                )
                .await?;
            emit(ctx, &v);
        }
        PkgDraftSkillCmd::Rm {
            repo,
            package,
            skill,
            path,
        } => {
            let v = ctx
                .client
                .post(
                    "/api/pkg/draft/skill/delete",
                    json!({"repo": repo, "package": package, "name": skill, "path": path}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
