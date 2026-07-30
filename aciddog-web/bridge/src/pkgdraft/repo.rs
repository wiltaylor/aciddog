//! Draft repo management: the draft path's credential, checkout status,
//! ensure/refresh, reset, and the repo listing handler.

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::git::{Cred, Failure, Git, Op};
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::{draft_dir, DraftStatus, FAST_TIMEOUT};

/* ------------------------------- credential ------------------------------ */

/// The child every draft git operation is. It is `crate::git`'s own
/// `Command::new` now, so there is nothing to thread through — but the
/// failures still have to say it, because a refused draft `git push` reaching
/// the browser as an aciddog-pkg failure is the exact misdirection #18 exists
/// to end.
const GIT: &str = "git";

/// The credential every network-touching draft git takes: the pkgcred per-URL
/// helpers, delivered as child-process env.
///
/// This is a **different mechanism** from the workspace repo credentials
/// `gitrepo` hands the same module. Those are one credential for one repo,
/// delivered as `GIT_ASKPASS` or `GIT_SSH_COMMAND`; these are
/// `credential.<url>.helper` entries riding in a `GIT_CONFIG_*` set — one per
/// *assigned package repo*, all of them present on every invocation, so the
/// same env authenticates a clone of any configured repo.
///
/// Which is why this path deliberately keeps [`crate::git::Helpers`]
/// `Configured`. [`Cred::without_helpers`] is reachable from here now — before
/// #27 the runner took a bare `&[(String, String)]`, so the flag had nowhere
/// to live at all — but switching it on would be *wrong* here rather than
/// merely unnecessary: `-c credential.helper=` empties the helper list, and on
/// this path the assigned credential **is** a helper.
/// `gitcred::git_config_env` already writes an empty `credential.<url>.helper`
/// ahead of each entry, which shadows an ambient helper for exactly the URL
/// that has a credential and leaves every other URL alone.
pub(super) fn draft_cred(env: &[(String, String)]) -> Cred<'_> {
    Cred::env(env)
}

/// git's failures, in the draft path's currency.
///
/// This impl lives here rather than beside `PkgError` because `pkgdraft` is
/// the only PkgError-shaped caller of the git module; `gitrepo` has the
/// mirror-image impl onto `GitError`.
///
/// The message is passed through **whole**, doubled `git` prefix and all:
/// `crate::git` is now the one place that formats a git failure, and re-cutting
/// its text here would be a second copy of exactly the thing #27 deleted.
impl From<Failure> for PkgError {
    fn from(e: Failure) -> Self {
        match e {
            // The classification this path never had (#27). An auth-shaped
            // refusal carries git's credential hint, and `InvalidInput` is
            // what `error.rs` renders as a 400 — a refused draft push is the
            // operator's token to fix, not an outage.
            Failure::Access(m) => PkgError::InvalidInput(m),
            // A git that ran and refused, and a git that could not be started:
            // different events, same answer to "whose failure is this" — the
            // child's, and it has to be named (#18). Neither carries an exit
            // code out of the git module, so both take `status: None`.
            Failure::Refused(m) | Failure::Spawn(m) => PkgError::CliFailed {
                bin: GIT.into(),
                status: None,
                stderr: m,
            },
            Failure::Timeout(m) => PkgError::Timeout(m),
        }
    }
}

/* ------------------------------- core ops -------------------------------- */

pub(super) async fn repo_url(state: &AppState, repo: &str) -> Result<String, PkgError> {
    let out = pkg::run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let v = pkg::json_result(out)?;
    let row = v["repos"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["name"].as_str() == Some(repo))
                .cloned()
        })
        .ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "no package repo named '{repo}' — add it from Packages → Build packages"
            ))
        })?;
    // Read-only repos (the container's built-in one) can be installed from
    // but never authored — this resolver is the choke point for every draft
    // operation.
    if row["readonly"].as_bool().unwrap_or(false) {
        return Err(PkgError::InvalidInput(format!(
            "repo '{repo}' is read-only (built into this installation) — its packages cannot \
             be modified"
        )));
    }
    row["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| PkgError::InvalidInput(format!("repo '{repo}' has no url")))
}

pub(super) async fn status(
    cfg: &crate::config::Config,
    repo: &str,
    expected_url: Option<&str>,
) -> DraftStatus {
    let dir = draft_dir(cfg, repo);
    let mut st = DraftStatus {
        path: dir.display().to_string(),
        ..Default::default()
    };
    if !dir.join(".git").exists() {
        return st;
    }
    st.cloned = true;
    // Every read here is local, so it takes the ambient credential and the
    // module's fast leash. A read that fails leaves its field at the default
    // rather than failing the call: this feeds a *listing* handler, and one
    // wedged checkout must not blank the other repos' rows.
    let git = Git::at(&dir);
    if let Ok(done) = git.run(Op::Status).await {
        st.dirty = !done.out.is_empty();
    }
    if let Some(expected) = expected_url {
        if let Ok(done) = git.run(Op::RemoteUrl).await {
            st.url_mismatch = done.out != expected;
        }
    }
    if let Ok(done) = git.run(Op::OriginHead).await {
        st.branch = done.out.strip_prefix("origin/").map(str::to_owned);
    }
    if let Some(branch) = st.branch.clone() {
        // HEAD first, so the pair reads ahead-then-behind — the opposite
        // order to gitrepo's `origin/…...HEAD`. See `Op::CountAheadBehind`.
        let range = format!("HEAD...origin/{branch}");
        if let Ok(done) = git.run(Op::CountAheadBehind(&range)).await {
            let mut parts = done.out.split_whitespace();
            st.ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            st.behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    st
}

/// Clone-if-missing, then refresh: fetch, and fast-forward when the tree is
/// clean with nothing local. Caller holds the draft lock.
pub(super) async fn ensure_and_refresh(
    state: &AppState,
    repo: &str,
) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let env = pkg::repo_cred_env(&state.cfg);
    let cred = draft_cred(&env);
    let slow = pkg::slow(&state.cfg);

    if !dir.join(".git").exists() {
        let parent = dir.parent().ok_or_else(|| {
            PkgError::Internal(format!("draft path has no parent: {}", dir.display()))
        })?;
        std::fs::create_dir_all(parent)
            .map_err(|e| PkgError::Internal(format!("create {}: {e}", parent.display())))?;
        // The clone's handle is the *parent*: the checkout it names does not
        // exist yet, so `-C` cannot point at it.
        Git::at(parent)
            .cred(cred)
            .timeout(slow)
            .run(Op::Clone {
                url: &url,
                into: &dir.display().to_string(),
            })
            .await?;
    }
    let git = Git::at(&dir).cred(cred);
    // Best-effort: a remote that will not report its HEAD still leaves a
    // usable checkout, it just has no default branch to compare against.
    let _ = git.run(Op::SetOriginHead).await;
    git.timeout(slow).run(Op::FetchTags).await?;

    let st = status(&state.cfg, repo, Some(&url)).await;
    if st.cloned && !st.dirty && st.ahead == 0 && !st.url_mismatch {
        if let Some(branch) = &st.branch {
            // Local, so ambient: the objects are already fetched.
            let target = format!("origin/{branch}");
            let _ = Git::at(&dir).run(Op::FastForward(&target)).await;
        }
    }
    Ok(status(&state.cfg, repo, Some(&url)).await)
}

/// Discard every local change (and re-clone on an origin-URL mismatch).
/// Caller holds the draft lock.
pub(super) async fn reset(state: &AppState, repo: &str) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let st = status(&state.cfg, repo, Some(&url)).await;
    if st.cloned && st.url_mismatch {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| PkgError::Internal(format!("remove {}: {e}", dir.display())))?;
        return ensure_and_refresh(state, repo).await;
    }
    if !st.cloned {
        return ensure_and_refresh(state, repo).await;
    }
    let env = pkg::repo_cred_env(&state.cfg);
    Git::at(&dir)
        .cred(draft_cred(&env))
        .timeout(pkg::slow(&state.cfg))
        .run(Op::FetchTags)
        .await?;
    // The two discards are local and take the ambient credential. Both, in
    // this order: the hard reset drops tracked work, and the clean drops the
    // untracked scaffolding a half-authored package leaves behind.
    if let Some(branch) = &st.branch {
        let target = format!("origin/{branch}");
        Git::at(&dir).run(Op::ResetHard(&target)).await?;
    }
    Git::at(&dir).run(Op::CleanUntracked).await?;
    Ok(status(&state.cfg, repo, Some(&url)).await)
}

/* -------------------------------- handlers ------------------------------- */

/// GET /api/pkg/draft/repos — configured repos joined with credential
/// assignments and draft checkout status.
pub async fn repos_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = pkg::run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let v = pkg::json_result(out)?;
    let assigned = crate::pkgcred::assignments(&state.cfg.gitcred_dir);
    let mut rows = Vec::new();
    if let Some(repos) = v["repos"].as_array() {
        for r in repos {
            // Read-only repos can't be authored — keep them out of the
            // Build-packages surface entirely (they still show up in
            // search/install).
            if r["readonly"].as_bool().unwrap_or(false) {
                continue;
            }
            let name = r["name"].as_str().unwrap_or_default().to_string();
            let url = r["url"].as_str().unwrap_or_default().to_string();
            let credential = assigned
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.credential.clone());
            let draft = status(&state.cfg, &name, Some(&url)).await;
            rows.push(json!({
                "name": name, "url": url, "credential": credential, "draft": draft,
            }));
        }
    }
    Ok(Json(json!({ "repos": rows })))
}

#[derive(Deserialize)]
pub struct RepoReq {
    repo: String,
}

/// POST /api/pkg/draft/ensure — clone if missing + refresh.
pub async fn ensure_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let st = ensure_and_refresh(&state, &req.repo).await?;
    Ok(Json(json!({ "status": st })))
}

/// POST /api/pkg/draft/reset — discard local edits.
pub async fn reset_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let st = reset(&state, &req.repo).await?;
    Ok(Json(json!({ "status": st })))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use aciddog_common::gitconfig;
    use axum::response::IntoResponse;

    use super::*;

    /// A repo with one commit on `main` and an `origin` that only the spy
    /// below can reach. Raw git, because this is fixture setup rather than a
    /// bridge operation — and a fake git is explicitly not what this suite
    /// tests against.
    fn fixture_repo(dir: &Path, origin: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("repo.wcl"), "repo \"t\" {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        run(&["remote", "add", "origin", origin]);
    }

    /// An `ssh` that refuses the way a real one refuses an unauthorised key,
    /// installed through the credential's own `GIT_SSH_COMMAND`. It is how
    /// this suite gets a *refused push* out of a real git with no network,
    /// no server and no fake git.
    ///
    /// git execs it, so it is written by
    /// [`crate::config::testing::write_executable`] — from a child process —
    /// rather than by `fs::write` + `set_permissions`. A write handle open in
    /// this process is shared into every child another test's thread forks in
    /// that window, and `execve` then refuses the file with `ETXTBSY`; #22
    /// measured the mechanism and that helper's header records it. The mode
    /// widens 0o700 → 0o755, which is immaterial: the fixture is exec'd by
    /// this same uid out of a tempdir.
    fn refusing_ssh(path: &Path) -> Vec<(String, String)> {
        crate::config::testing::write_executable(
            path,
            "#!/bin/sh\necho 'git@nowhere.invalid: Permission denied (publickey).' >&2\nexit 255\n",
        );
        vec![("GIT_SSH_COMMAND".to_string(), path.display().to_string())]
    }

    /// The draft path is the bridge running git itself, *and* the one place a
    /// second, independently-built `GIT_CONFIG_*` set (pkgcred's per-URL
    /// helpers) is applied over whatever the bridge inherited — so it is both
    /// halves of t-51e53d5a3f64 in one credential. A count that outruns its
    /// pairs must never reach the child: it would cost every draft clone,
    /// fetch and push, with an error naming a config key rather than the
    /// credential machinery.
    ///
    /// The guard now lives in `crate::git::build` and is asserted there too;
    /// this keeps the *draft path's own* credential under the same guarantee,
    /// because that is what #27 moved and what t-51e53d5a3f64 was about.
    #[tokio::test]
    async fn the_draft_credential_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("r");
        fixture_repo(&dir, "https://nowhere.invalid/r.git");
        // Over-declared count with no pairs behind it: fatal to git as it
        // stands, whatever else the environment holds.
        let env = [(gitconfig::COUNT.to_string(), "20".to_string())];

        let done = Git::at(&dir)
            .cred(draft_cred(&env))
            .run(Op::Status)
            .await
            .expect("git refused the repaired set");
        assert!(done.out.is_empty(), "fixture tree is clean: {}", done.out);
        let done = Git::at(&dir)
            .cred(draft_cred(&env))
            .run(Op::RemoteUrl)
            .await
            .expect("git refused the repaired set");
        assert_eq!(done.out, "https://nowhere.invalid/r.git");
    }

    /// The classification #27 came for. The draft path runs the same commands
    /// against the same private repos with the same credentials as the
    /// canonical one, and until it went through `crate::git` a refused push
    /// surfaced as an opaque `pkg_cli_failed` 500 — a server fault, for a
    /// token the operator has to widen.
    #[tokio::test]
    async fn a_refused_draft_push_is_an_access_failure_with_a_hint() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("r");
        fixture_repo(&dir, "ssh://git@nowhere.invalid/r.git");
        let env = refusing_ssh(&temp.path().join("ssh.sh"));

        let failure = Git::at(&dir)
            .cred(draft_cred(&env))
            .run(Op::Push {
                refspec: "HEAD",
                set_upstream: false,
                follow_tags: true,
            })
            .await
            .expect_err("the spy refuses every connection");

        match PkgError::from(failure) {
            PkgError::InvalidInput(m) => {
                assert!(m.contains("refused access"), "{m}");
                // The hint is the useful half: the commonest cause is a token
                // that can read packages but not write source.
                assert!(m.contains("read:packages-only"), "{m}");
            }
            other => panic!("expected an access failure, got {other:?}"),
        }
    }

    /// …and it has to *reach the browser* as a 400. `InvalidInput` is the
    /// only PkgError variant `error.rs` renders that way, so the mapping and
    /// the status are asserted together — a later variant swap would keep the
    /// hint and silently restore the 500.
    #[test]
    fn the_access_failure_is_a_400_and_a_refusal_still_names_git() {
        let denied: PkgError = Failure::Access("git push was refused access: nope".into()).into();
        let status = ApiError::from(denied).into_response().status();
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        // Everything else stays a named child failure (#18): a draft git that
        // refused must not read as an aciddog-pkg failure.
        match PkgError::from(Failure::Refused("git push failed: corrupt".into())) {
            PkgError::CliFailed { bin, stderr, .. } => {
                assert_eq!(bin, "git");
                assert!(stderr.contains("corrupt"), "{stderr}");
            }
            other => panic!("expected CliFailed, got {other:?}"),
        }
        assert!(matches!(
            PkgError::from(Failure::Timeout("git fetch timed out".into())),
            PkgError::Timeout(_)
        ));
        assert!(matches!(
            PkgError::from(Failure::Spawn("no such file".into())),
            PkgError::CliFailed { .. }
        ));
    }
}
