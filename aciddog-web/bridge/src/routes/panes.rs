//! Tab, pane and layout handlers.

use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::sessions::{OpenPane, PaneKind, SplitTarget, SubmanLogin};

use super::AppState;

#[derive(Deserialize)]
pub(super) struct TabCreateReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn tab_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_tab(&req.workspace_id, req.name)?;
    Ok(Json(json!({ "tab_id": id })))
}

#[derive(Deserialize)]
pub(super) struct TabIdReq {
    tab_id: String,
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn tab_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.tab(&req.tab_id).close()?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn tab_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    let name = req
        .name
        .ok_or_else(|| ApiError::bad_request("missing 'name'"))?;
    state.sessions.tab(&req.tab_id).rename(name)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct PaneOpenReq {
    tab_id: String,
    kind: PaneKind,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<SplitTarget>,
    /// Launch `aciddog-run run <harness>` in the pane instead of the shell.
    #[serde(default)]
    agent: Option<String>,
    /// Agent-definition name of the session being attached to, used as the
    /// pane title (see `Pane.agent_name`). Optional: the attach route fills
    /// it from the session registry, plain harness panes have none.
    #[serde(default)]
    agent_name: Option<String>,
    /// Launch `aciddog-subman login <provider> --name <name>` in the pane
    /// (interactive subscription login). Mutually exclusive with `agent`.
    #[serde(default)]
    subman_login: Option<SubmanLogin>,
}

pub(super) async fn pane_open(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneOpenReq>,
) -> Result<Json<crate::sessions::Pane>, ApiError> {
    let is_agent = req.agent.is_some();
    let pane = state.sessions.open_pane(OpenPane {
        tab_id: req.tab_id,
        kind: req.kind,
        cwd: req.cwd.map(PathBuf::from),
        url: req.url,
        target: req.target,
        agent: req.agent,
        agent_name: req.agent_name,
        subman_login: req.subman_login,
    })?;
    // Agent panes exec the harness directly (no bashrc `webui display`), so
    // start the workspace desktop their DISPLAY points at. Detached: the
    // harness takes seconds to boot, desktop-up is idempotent.
    if is_agent && state.cfg.feature_desktop {
        let workspace_id = pane.workspace_id.clone();
        let state = state.clone();
        tokio::spawn(async move {
            crate::desktop::ensure_for_workspace(&state.desktops, &state.sessions, &workspace_id)
                .await;
        });
    }
    Ok(Json(pane))
}

#[derive(Deserialize)]
pub(super) struct PaneIdReq {
    pane_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

pub(super) async fn pane_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.pane(&req.pane_id).close()?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn pane_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let title = req
        .title
        .ok_or_else(|| ApiError::bad_request("missing 'title'"))?;
    state.sessions.pane(&req.pane_id).rename(title)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn pane_focus(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.pane(&req.pane_id).focus()?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct PaneMoveReq {
    pane_id: String,
    /// Destination tab; omitted → a new tab in the pane's workspace.
    #[serde(default)]
    to_tab_id: Option<String>,
    /// Where in the destination tree; omitted → focused/first leaf, row-after.
    #[serde(default)]
    target: Option<SplitTarget>,
}

/// Returns the destination tab id so the client can select the (possibly
/// newly created) tab without guessing.
pub(super) async fn pane_move(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneMoveReq>,
) -> Result<Json<Value>, ApiError> {
    let tab_id = state
        .sessions
        .move_pane(&req.pane_id, req.to_tab_id.as_deref(), req.target)?;
    Ok(Json(json!({ "tab_id": tab_id })))
}

pub(super) async fn pane_set_url(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let url = req
        .url
        .ok_or_else(|| ApiError::bad_request("missing 'url'"))?;
    state.sessions.pane(&req.pane_id).set_url(url)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct RatioReq {
    tab_id: String,
    split_id: u64,
    ratio: f32,
}

pub(super) async fn layout_ratio(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RatioReq>,
) -> Result<StatusCode, ApiError> {
    state
        .sessions
        .tab(&req.tab_id)
        .set_ratio(req.split_id, req.ratio)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    //! The pane, tab and layout surface through the real router (#33).
    //!
    //! **What these tests are for.** Most handlers here are one store call
    //! wide, and the store's own rules — split placement, cross-workspace
    //! refusals, harness allowlisting — belong to `sessions/mod.rs`'s suite
    //! and are tested there. What is only reachable from this side is
    //! everything *around* the call: the request shapes the frontend sends,
    //! the answer bodies it reads (`{tab_id}`, the `Pane`), the missing-field
    //! 400s the handlers raise themselves, the `SessionError` → HTTP status
    //! mapping, and `pane_open`'s detached desktop ensure — which is policy
    //! the store does not have and cannot be tested anywhere else.
    //!
    //! So `tab_close`, `pane_close` and `pane_focus` get no test of their
    //! own: they add nothing to the store call, and a test that posted to
    //! them and asserted the store changed would only be proving `serde`
    //! works. They appear below as steps of the round-trips that *do* have a
    //! subject — routing, and the 404 a vanished id must produce.
    //!
    //! **What a fake PTY host cannot catch here (#25):** `SpawnRecord` keeps
    //! what the store passed it and drops `workspace_root` and `path`, so a
    //! pane's cwd confinement and its PATH prepend are provable only through
    //! the real host and `workspace_spawn`'s own tests. The `cwd` asserted
    //! below is the value the store *chose*, not the directory a child would
    //! have landed in.

    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::StatusCode;
    use serde_json::{json, Value};

    use super::super::testkit::{harness, harness_with_desktop, Harness};

    /// A fresh tab in the first workspace, through the route that makes one.
    async fn tab(h: &Harness) -> String {
        let (status, body) = h
            .user_post(
                "/api/tab/create",
                json!({ "workspace_id": h.workspaces[0], "name": "work" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        parse(&body)["tab_id"].as_str().unwrap().to_string()
    }

    /// Open a pane and hand back the `Pane` the route answered with.
    async fn open(h: &Harness, body: Value) -> Value {
        let (status, body) = h.user_post("/api/pane/open", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        parse(&body)
    }

    fn parse(body: &str) -> Value {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("not json: {e}: {body}"))
    }

    #[tokio::test]
    async fn tabs_are_created_renamed_and_closed_through_the_snapshot() {
        let h = harness();
        let tab = tab(&h).await;

        let snapshot = h.snapshot().await;
        let found = snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == Value::String(tab.clone()))
            .expect("the created tab is missing from the snapshot");
        assert_eq!(found["name"], "work");
        assert_eq!(found["workspace_id"], h.workspaces[0]);

        let (status, body) = h
            .user_post(
                "/api/tab/rename",
                json!({ "tab_id": tab, "name": "renamed" }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        // The name check belongs to the handler, not the store: `TabIdReq`
        // serves both close and rename, so `name` has to be optional on the
        // wire and only rename can say it is required.
        let (status, body) = h
            .user_post("/api/tab/rename", json!({ "tab_id": tab }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("missing 'name'"), "{body}");

        // A tab that never existed is a 404, not a 500 — the mapping is
        // `SessionError::NotFound`'s and applies to every route here.
        let (status, _) = h
            .user_post(
                "/api/tab/rename",
                json!({ "tab_id": "t-gone", "name": "x" }),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, body) = h
            .user_post("/api/tab/close", json!({ "tab_id": tab }))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let snapshot = h.snapshot().await;
        assert!(
            !snapshot["tabs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == Value::String(tab.clone())),
            "the closed tab is still in the snapshot"
        );
        // Its layout goes with it; a key left behind is a leak the client
        // renders as a phantom grid.
        assert!(snapshot["layouts"].get(&tab).is_none(), "{snapshot}");
    }

    /// A terminal pane is the only kind that hosts a process, and which
    /// process it is comes from the store — but that the *route* passed the
    /// kind, the cwd and the harness through is only visible here.
    #[tokio::test]
    async fn pane_open_hosts_a_process_for_terminals_and_nothing_for_the_rest() {
        let h = harness();
        let tab = tab(&h).await;
        let root = h.state.sessions.workspace_root(&h.workspaces[0]).unwrap();
        let before = h.pty.spawns().len();

        let pane = open(&h, json!({ "tab_id": tab, "kind": "terminal" })).await;
        let spawn = h.pty.last();
        assert_eq!(h.pty.spawns().len(), before + 1);
        assert_eq!(spawn.pane_id, pane["id"].as_str().unwrap());
        assert_eq!(spawn.command(), vec!["/bin/sh"]);
        assert_eq!(spawn.cwd, root);
        assert_eq!(spawn.workspace_id, h.workspaces[0]);

        // Web, files and desktop panes are pure state. A spawn here would be
        // a browser tab silently owning a shell.
        for kind in ["web", "files", "desktop"] {
            open(&h, json!({ "tab_id": tab, "kind": kind })).await;
        }
        assert_eq!(h.pty.spawns().len(), before + 1);
    }

    /// The two specs that make a pane run something other than the shell.
    /// Both are the *route's* fields — `agent` and `subman_login` arrive as
    /// JSON and nothing else in the crate parses them — and both become argv,
    /// which is exactly what a regression would corrupt silently.
    #[tokio::test]
    async fn pane_open_turns_the_agent_and_login_specs_into_argv() {
        let h = harness();
        let tab = tab(&h).await;

        open(
            &h,
            json!({ "tab_id": tab, "kind": "terminal", "agent": "claude" }),
        )
        .await;
        let spawn = h.pty.last();
        assert!(spawn.program.ends_with("aciddog-run"), "{}", spawn.program);
        assert_eq!(spawn.args, vec!["run", "claude"]);

        open(
            &h,
            json!({
                "tab_id": tab,
                "kind": "terminal",
                "subman_login": { "provider": "claude", "name": "work" },
            }),
        )
        .await;
        assert_eq!(
            h.pty.last().command(),
            vec!["aciddog-subman", "login", "claude", "--name", "work"]
        );

        // The store's refusals have to arrive as 400s: a harness name becomes
        // an argv element, and "unknown harness" is the caller's mistake.
        for bad in [
            json!({ "tab_id": tab, "kind": "terminal", "agent": "rm -rf /" }),
            json!({ "tab_id": tab, "kind": "web", "agent": "claude" }),
            json!({ "tab_id": tab, "kind": "terminal",
                    "subman_login": { "provider": "claude", "name": "../escape" } }),
        ] {
            let (status, body) = h.user_post("/api/pane/open", bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
    }

    /// `pane_open`'s one piece of policy the store knows nothing about. An
    /// agent pane execs the harness directly, so it never runs the container
    /// bashrc's `webui display`, and the DISPLAY it was handed points at a
    /// desktop nothing has started — the handler starts it, detached, because
    /// the ensure takes seconds and a pane must open now.
    ///
    /// **Caught while parked, deliberately.** `ensure_display` takes the
    /// desktop tracker's lock *before* it spawns anything, so a lock held for
    /// the whole test stops the task one step short of running `desktop-up` —
    /// which inside the container is a real binary that would start an X
    /// server this suite would then leak. The observable is the task itself:
    /// it owns a clone of `AppState`, so it holds the tracker `Arc` for as
    /// long as it stays parked, and the holder count is `+1` exactly while it
    /// lives. An `.await` in place of the `tokio::spawn` would park the
    /// *request* on that same lock, so the open is given a deadline — a
    /// regression that undetaches the ensure has to fail, not hang.
    #[tokio::test]
    async fn pane_open_ensures_the_workspace_desktop_for_agent_panes_only() {
        let h = harness_with_desktop();
        let tab = tab(&h).await;
        let _parked = h.state.desktops.lock().await;
        let idle = Arc::strong_count(&h.state.desktops);

        // A plain terminal gets a shell, a bashrc and `webui display` of its
        // own; it must not pay for a desktop start here.
        open(&h, json!({ "tab_id": tab, "kind": "terminal" })).await;
        assert_eq!(
            settled(&h).await,
            idle,
            "a plain terminal pane ensured a desktop"
        );

        let open_agent = open(
            &h,
            json!({ "tab_id": tab, "kind": "terminal", "agent": "claude" }),
        );
        tokio::time::timeout(Duration::from_secs(5), open_agent)
            .await
            .expect("pane/open waited on the desktop ensure instead of detaching it");
        assert_eq!(
            settled(&h).await,
            idle + 1,
            "an agent pane left no detached desktop ensure"
        );
    }

    /// …and with the feature off — the shipped default outside the container,
    /// where the host's own DISPLAY wins — the same request must start
    /// nothing at all.
    #[tokio::test]
    async fn an_agent_pane_ensures_no_desktop_when_the_feature_is_off() {
        let h = harness();
        let tab = tab(&h).await;
        let _parked = h.state.desktops.lock().await;
        let idle = Arc::strong_count(&h.state.desktops);

        open(
            &h,
            json!({ "tab_id": tab, "kind": "terminal", "agent": "claude" }),
        )
        .await;
        assert_eq!(settled(&h).await, idle);
    }

    /// How many holders the desktop tracker has once the in-flight request
    /// has let go of its `AppState` clones. A detached ensure parked on the
    /// tracker's lock never lets go, which is what makes the count an
    /// assertion rather than a race: transient holders are gone within the
    /// settle, a parked task is still there after any wait at all.
    async fn settled(h: &Harness) -> usize {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Arc::strong_count(&h.state.desktops)
    }

    #[tokio::test]
    async fn pane_rename_and_focus_need_the_pane_they_name() {
        let h = harness();
        let tab = tab(&h).await;
        let pane = open(&h, json!({ "tab_id": tab, "kind": "files" })).await;
        let id = pane["id"].as_str().unwrap().to_string();

        // Same story as tab rename: `PaneIdReq` serves four routes, so the
        // title is optional on the wire and only this handler requires it.
        let (status, body) = h
            .user_post("/api/pane/rename", json!({ "pane_id": id }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("missing 'title'"), "{body}");

        let (status, _) = h
            .user_post(
                "/api/pane/rename",
                json!({ "pane_id": id, "title": "notes" }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = h
            .user_post("/api/pane/focus", json!({ "pane_id": id }))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let snapshot = h.snapshot().await;
        let found = snapshot["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == Value::String(id.clone()))
            .expect("the pane is missing from the snapshot");
        assert_eq!(found["title"], "notes");
        let owning_tab = snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == Value::String(tab.clone()))
            .unwrap();
        assert_eq!(owning_tab["focused_pane_id"], Value::String(id.clone()));

        // Closing is idempotent from the client's side only in that the
        // second attempt is a clean 404 — two browsers closing the same pane
        // must not produce a 500.
        let (status, _) = h
            .user_post("/api/pane/close", json!({ "pane_id": id }))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = h
            .user_post("/api/pane/close", json!({ "pane_id": id }))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = h
            .user_post("/api/pane/focus", json!({ "pane_id": id }))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn pane_set_url_wants_a_url_and_a_web_pane() {
        let h = harness();
        let tab = tab(&h).await;
        let web = open(
            &h,
            json!({ "tab_id": tab, "kind": "web", "url": "http://example.com/x" }),
        )
        .await;
        let web_id = web["id"].as_str().unwrap().to_string();
        assert_eq!(web["url"], "http://example.com/x");

        let (status, body) = h
            .user_post("/api/pane/set_url", json!({ "pane_id": web_id }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("missing 'url'"), "{body}");

        let (status, _) = h
            .user_post(
                "/api/pane/set_url",
                json!({ "pane_id": web_id, "url": "http://example.com/y" }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let snapshot = h.snapshot().await;
        let found = snapshot["panes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == Value::String(web_id.clone()))
            .unwrap();
        assert_eq!(found["url"], "http://example.com/y");

        // A terminal has no url to set; the store says so and it must reach
        // the client as its mistake, not the server's.
        let files = open(&h, json!({ "tab_id": tab, "kind": "files" })).await;
        let (status, _) = h
            .user_post(
                "/api/pane/set_url",
                json!({ "pane_id": files["id"], "url": "http://example.com/z" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The move route answers with the destination tab id precisely because
    /// the destination may not have existed when the request was sent — an
    /// omitted `to_tab_id` mints one. A client that has to guess selects the
    /// wrong tab, so the body is the contract.
    #[tokio::test]
    async fn pane_move_answers_with_the_tab_it_landed_in() {
        let h = harness();
        let tab = tab(&h).await;
        let first = open(&h, json!({ "tab_id": tab, "kind": "files" })).await;
        let second = open(&h, json!({ "tab_id": tab, "kind": "files" })).await;

        // Within the tab, onto a named pane and in a named direction: the
        // `SplitTarget` shape is this route's wire contract with the grid.
        let (status, body) = h
            .user_post(
                "/api/pane/move",
                json!({
                    "pane_id": second["id"],
                    "to_tab_id": tab,
                    "target": { "pane_id": first["id"], "dir": "col" },
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(parse(&body)["tab_id"], Value::String(tab.clone()));
        assert_eq!(h.snapshot().await["layouts"][&tab]["dir"], "col");

        // No destination: a tab is minted and named in the answer.
        let (status, body) = h
            .user_post("/api/pane/move", json!({ "pane_id": second["id"] }))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let landed = parse(&body)["tab_id"].as_str().unwrap().to_string();
        assert_ne!(landed, tab, "the pane never left its tab");
        let snapshot = h.snapshot().await;
        assert_eq!(
            snapshot["layouts"][&landed],
            json!({ "type": "leaf", "pane_id": second["id"] })
        );
        assert!(snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == Value::String(landed.clone())));
    }

    /// Split ids are the one identifier the client never invents: the server
    /// mints them, publishes them in the snapshot's layout tree, and the
    /// divider drag posts one straight back. This is that loop.
    #[tokio::test]
    async fn layout_ratio_addresses_the_split_the_snapshot_published() {
        let h = harness();
        let tab = tab(&h).await;
        open(&h, json!({ "tab_id": tab, "kind": "files" })).await;
        open(&h, json!({ "tab_id": tab, "kind": "files" })).await;

        let layout = h.snapshot().await["layouts"][&tab].clone();
        assert_eq!(layout["type"], "split");
        assert_eq!(layout["ratio"], 0.5);
        let split = layout["id"].as_u64().expect("the split has no id");

        let (status, body) = h
            .user_post(
                "/api/layout/ratio",
                json!({ "tab_id": tab, "split_id": split, "ratio": 0.25 }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(h.snapshot().await["layouts"][&tab]["ratio"], 0.25);

        // An id no split in this tab carries is a 404 rather than a silent
        // no-op: a divider addressing a stale id must be visible.
        let (status, _) = h
            .user_post(
                "/api/layout/ratio",
                json!({ "tab_id": tab, "split_id": split + 999, "ratio": 0.25 }),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
