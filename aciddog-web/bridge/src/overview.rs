//! `GET /api/overview` — the container-global dashboard snapshot.
//!
//! Everything else on the bridge is workspace-scoped (`/api/task/board`,
//! `/api/workspace/agents`), so the dashboard would otherwise need one request
//! per workspace. This route answers in one round trip:
//!
//! - **agents**: one `aciddog-run sessions --json` shell-out for the whole
//!   machine, each session mapped to a workspace by canonicalised cwd prefix
//!   (longest root wins, so a session in `<ws>/<repo>/.tree/<wt>` belongs to
//!   `<ws>`);
//! - **tasks**: per-board active/done counts plus the four-bucket breakdown,
//!   computed here so the frontend stays dumb. The daemon has no status enum —
//!   the column a card sits in IS its status, and the rightmost column (highest
//!   `order`) is the done column;
//! - **resources**: CPU, memory and per-filesystem disk usage of the machine
//!   this runs on ([`resources`]). Extending this route rather than adding one
//!   is deliberate: `routes/policy.rs` has no `/api/overview` entry, so the
//!   fail-closed table already treats it as installation-wide, and a new route
//!   would force a fresh classification decision for the same data.
//!
//! The task reads are four separate RPCs, so they are not one atomic snapshot:
//! a card moved mid-request can be mis-bucketed by one. That is acceptable for
//! a dashboard — no locking. A missing task daemon is not an error here either:
//! the dashboard must render when taskd is down, so it degrades to
//! `{"available": false, "boards": []}` with HTTP 200. The resources block is
//! held to the same contract, per metric, and so is the agents block: a runner
//! that is not installed or will not answer degrades to
//! `{"available": false, "sessions": [], "unavailable": "<why>"}`, also 200.
//!
//! **Nothing on this route returns an error.** Every block is one source that
//! can be down independently, and the point of a cross-workspace snapshot is
//! that it renders when things are down — so a `?` here is a bug by
//! construction: it hands one failed source the power to blank three healthy
//! cards. Add a source, and it degrades with a reason like the three above.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;

mod resources;

pub use resources::{CpuTracker, OverviewResources};

#[derive(Debug, Serialize)]
pub struct OverviewWorkspace {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct OverviewAgent {
    /// The workspace whose root contains this session's cwd; `None` for
    /// sessions started outside every workspace.
    pub workspace_id: Option<String>,
    pub pid: u32,
    pub harness: String,
    pub agent_name: Option<String>,
    /// Live aciddog-run state (idle|working|blocked|…); `None` = not reported.
    pub state: Option<String>,
    pub pinned: bool,
    pub mail_worker: bool,
    pub chat: bool,
    pub cwd: String,
    /// The subman account this session was launched on, as the resolved
    /// qualified `provider/name` (aciddog-run resolves it at spawn); `None` =
    /// launched with no `--subscription`, i.e. on whatever account was
    /// globally active. Subman accounts are machine-global, so the per-account
    /// agent counts in Settings → Subscriptions have to aggregate across every
    /// workspace — which is what this route already does.
    pub subscription: Option<String>,
}

/// Per-board task counts. `active` = cards outside the done column and equals
/// `blocked + queued + working + waiting`; `done` is counted separately.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct OverviewBoard {
    pub id: String,
    pub workspace: String,
    pub name: String,
    pub active: u32,
    pub done: u32,
    pub blocked: u32,
    pub queued: u32,
    pub working: u32,
    pub waiting: u32,
}

#[derive(Debug, Default, Serialize)]
pub struct OverviewTasks {
    /// False when the task daemon is unreachable — the card shows the standard
    /// offline hint rather than an error.
    pub available: bool,
    pub boards: Vec<OverviewBoard>,
}

/// Live `aciddog-run` sessions, or the unavailable shape when the runner could
/// not be asked.
///
/// A block rather than the bare list it used to be, for the same reason
/// [`OverviewTasks`] is one: an empty list is a real answer ("nothing is
/// running") and a card that renders it as such when the truth is "we could not
/// ask" is lying. Both halves of the module's existing vocabulary appear here —
/// taskd's `available` flag, and the reason string the resources block carries
/// per metric — because one source with one failure needs exactly one of each.
#[derive(Debug, Default, Serialize)]
pub struct OverviewAgents {
    /// False when `aciddog-run` could not be listed: not installed, or it ran
    /// and refused. Never "there are no sessions".
    pub available: bool,
    pub sessions: Vec<OverviewAgent>,
    /// Why, when `available` is false — the runner's own diagnosis, which is
    /// what makes the degraded card actionable (`aciddog-run` missing reads
    /// very differently from a wedged registry). `None` while available.
    pub unavailable: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub workspaces: Vec<OverviewWorkspace>,
    /// Live sessions. Independently absent, with a reason — see
    /// [`OverviewAgents`].
    pub agents: OverviewAgents,
    pub tasks: OverviewTasks,
    /// Machine CPU/memory/disk. Always present; each metric is independently
    /// absent with a reason.
    pub resources: OverviewResources,
}

// --- daemon rows we actually read -------------------------------------------
// Deliberately minimal mirrors of aciddog-task's model: this route only
// counts, and a narrow shape keeps daemon-side additions from breaking it.

#[derive(Debug, Deserialize)]
struct BoardRow {
    id: String,
    #[serde(default)]
    workspace: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct ColumnRow {
    id: String,
    order: u32,
}

#[derive(Debug, Deserialize)]
struct QuestionRow {
    #[serde(default)]
    answer: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct TaskRow {
    board: String,
    column: String,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    blocked: Option<serde_json::Value>,
    #[serde(default)]
    questions: Vec<QuestionRow>,
    #[serde(default)]
    queued_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AgentRow {
    id: String,
    status: String,
}

/// The workspace a session belongs to: the longest workspace root that is a
/// prefix of `cwd`. Paths are compared component-wise, so `/w/app` is not a
/// prefix of `/w/apple`, and a nested workspace beats its parent.
fn workspace_for_path<'a>(roots: &'a [(String, PathBuf)], cwd: &Path) -> Option<&'a str> {
    roots
        .iter()
        .filter(|(_, root)| cwd.starts_with(root))
        .max_by_key(|(_, root)| root.components().count())
        .map(|(id, _)| id.as_str())
}

/// Fold the daemon's boards/columns/tasks/agents into per-board counts.
///
/// The four active buckets are mutually exclusive and applied in priority
/// order — blocked, queued, working, waiting — so they always sum to `active`.
fn bucket_boards(
    boards: &[BoardRow],
    columns: &HashMap<String, Vec<ColumnRow>>,
    tasks: &[TaskRow],
    online_agents: &HashSet<String>,
) -> Vec<OverviewBoard> {
    // The rightmost column (highest `order`) completes a card. A board with no
    // columns has no done column, so every card on it counts as active.
    let done_column: HashMap<&str, &str> = columns
        .iter()
        .filter_map(|(board, cols)| {
            let done = cols.iter().max_by_key(|c| c.order)?;
            Some((board.as_str(), done.id.as_str()))
        })
        .collect();
    let mut out: Vec<OverviewBoard> = boards
        .iter()
        .map(|b| OverviewBoard {
            id: b.id.clone(),
            workspace: b.workspace.clone(),
            name: b.name.clone(),
            ..OverviewBoard::default()
        })
        .collect();
    // `out` is built from `boards` in order, so one index addresses both.
    let index: HashMap<&str, usize> = boards
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id.as_str(), i))
        .collect();
    for task in tasks {
        let Some(&i) = index.get(task.board.as_str()) else {
            continue; // a board the list didn't include (deleted mid-request)
        };
        if done_column.get(task.board.as_str()) == Some(&task.column.as_str()) {
            out[i].done += 1;
            continue;
        }
        out[i].active += 1;
        let unanswered = task.questions.iter().any(|q| q.answer.is_none());
        if task.blocked.as_ref().is_some_and(|b| !b.is_null()) || unanswered {
            out[i].blocked += 1;
        } else if task.queued_at.is_some() {
            out[i].queued += 1;
        } else if task
            .assignee
            .as_deref()
            .is_some_and(|a| online_agents.contains(a))
        {
            out[i].working += 1;
        } else {
            out[i].waiting += 1;
        }
    }
    out
}

/// Per-board task counts, or the offline shape when taskd is down.
async fn task_overview(state: &AppState) -> OverviewTasks {
    let sock = &state.cfg.taskd_sock;
    let boards: Vec<BoardRow> = match crate::taskman::call(sock, "board.list", json!({})).await {
        Ok(value) => serde_json::from_value(value["boards"].clone()).unwrap_or_default(),
        Err(error) => {
            tracing::debug!(error = ?error, "overview: board.list failed");
            return OverviewTasks::default();
        }
    };
    let mut columns: HashMap<String, Vec<ColumnRow>> = HashMap::new();
    for board in &boards {
        match crate::taskman::call(sock, "column.list", json!({"board": board.id})).await {
            Ok(value) => {
                let cols: Vec<ColumnRow> =
                    serde_json::from_value(value["columns"].clone()).unwrap_or_default();
                columns.insert(board.id.clone(), cols);
            }
            Err(error) => {
                tracing::debug!(board = %board.id, error = ?error, "overview: column.list failed");
                return OverviewTasks::default();
            }
        }
    }
    // No `include_archived` here, deliberately: archived cards are filed away,
    // so the dashboard's per-workspace counts (done included) stop counting
    // them the moment a column is archived. The orphan-worktree sweep is the
    // one caller that needs them (see `TaskdBoard::list_tasks`).
    let tasks: Vec<TaskRow> = match crate::taskman::call(sock, "task.list", json!({})).await {
        Ok(value) => serde_json::from_value(value["tasks"].clone()).unwrap_or_default(),
        Err(error) => {
            tracing::debug!(error = ?error, "overview: task.list failed");
            return OverviewTasks::default();
        }
    };
    let agents: Vec<AgentRow> = match crate::taskman::call(sock, "agent.list", json!({})).await {
        Ok(value) => serde_json::from_value(value["agents"].clone()).unwrap_or_default(),
        Err(error) => {
            tracing::debug!(error = ?error, "overview: agent.list failed");
            return OverviewTasks::default();
        }
    };
    let online: HashSet<String> = agents
        .into_iter()
        .filter(|a| a.status == "online")
        .map(|a| a.id)
        .collect();
    OverviewTasks {
        available: true,
        boards: bucket_boards(&boards, &columns, &tasks, &online),
    }
}

/// Live sessions mapped to workspaces, or the unavailable shape when the
/// runner could not be listed.
///
/// The `?` this replaced was the last one in the handler: `runner_sessions_all`
/// was the one call here that could fail the *route*, so an aciddog-web with no
/// `aciddog-run` answered 404 for the dashboard as a whole and a wedged one
/// answered 504 — taking Tasks, Resources and the subscription cards down with
/// the Agents card, which is exactly what every other read here is written to
/// avoid. #19 fixed how those two are *classified*; nothing about a
/// cross-workspace snapshot wants either of them to be terminal.
///
/// The error is kept as its message rather than its status: the card has no use
/// for a status code, and `ApiError` is where the classification already lives.
async fn agent_overview(state: &AppState, roots: &[(String, PathBuf)]) -> OverviewAgents {
    let sessions = match crate::routes::runner_sessions_all(state).await {
        Ok(sessions) => sessions,
        Err(error) => {
            tracing::debug!(error = ?error, "overview: aciddog-run sessions failed");
            return OverviewAgents {
                unavailable: Some(error.message().to_string()),
                ..OverviewAgents::default()
            };
        }
    };
    OverviewAgents {
        available: true,
        sessions: sessions
            .into_iter()
            .map(|s| {
                let cwd = std::fs::canonicalize(&s.cwd).unwrap_or_else(|_| PathBuf::from(&s.cwd));
                OverviewAgent {
                    workspace_id: workspace_for_path(roots, &cwd).map(str::to_owned),
                    pid: s.pid,
                    harness: s.harness,
                    agent_name: s.agent_name,
                    state: s.state,
                    pinned: s.pinned,
                    mail_worker: s.mail_worker,
                    chat: s.chat,
                    cwd: s.cwd,
                    subscription: s.subscription,
                }
            })
            .collect(),
        unavailable: None,
    }
}

pub async fn overview_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Overview>, ApiError> {
    let snapshot = state.sessions.snapshot();
    // Canonicalised roots for the cwd → workspace mapping. A root that can't
    // be canonicalised (deleted under us) falls back to its raw path.
    let roots: Vec<(String, PathBuf)> = snapshot
        .workspaces
        .iter()
        .map(|w| {
            let root = std::fs::canonicalize(&w.root).unwrap_or_else(|_| PathBuf::from(&w.root));
            (w.id.clone(), root)
        })
        .collect();
    let agents = agent_overview(&state, &roots).await;
    // `statvfs` is the one read here that can block for a long time: it is a
    // synchronous syscall against whatever server backs the mount, so a wedged
    // NFS or fuse mount parks the thread rather than returning an error the
    // per-metric degradation could catch. On a blocking pool that costs one
    // pooled thread; on an async worker it would stall unrelated requests. The
    // /proc reads are microseconds and would not need this on their own.
    // A panicked join degrades to `Default` — every metric absent — which is
    // the same contract as an unreadable file, not a failed route.
    let tracker = state.cpu_sampler.clone();
    let workspaces_dir = state.cfg.workspaces_dir.clone();
    let resources = tokio::task::spawn_blocking(move || {
        resources::collect(
            &resources::ResourceRoots::default(),
            &workspaces_dir,
            &tracker,
        )
    })
    .await
    .unwrap_or_default();
    Ok(Json(Overview {
        workspaces: snapshot
            .workspaces
            .iter()
            .map(|w| OverviewWorkspace {
                id: w.id.clone(),
                name: w.name.clone(),
            })
            .collect(),
        agents,
        tasks: task_overview(&state).await,
        // Note the absence of a `?` anywhere above: no read on this route may
        // fail it. Each degrades to "unavailable" on its own, so an unreadable
        // `/proc`, a stopped daemon or a missing runner cannot blank the cards
        // next to it.
        resources,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::auth::Caller;
    use crate::config::testing::{Answer, Daemon, Siblings};
    use crate::config::Config;

    fn roots(pairs: &[(&str, &str)]) -> Vec<(String, PathBuf)> {
        pairs
            .iter()
            .map(|(id, root)| ((*id).to_owned(), PathBuf::from(root)))
            .collect()
    }

    #[test]
    fn maps_a_repo_checkout_to_its_workspace() {
        let roots = roots(&[("ws-1", "/work/one"), ("ws-2", "/work/two")]);
        assert_eq!(
            workspace_for_path(&roots, Path::new("/work/one/aciddog")),
            Some("ws-1")
        );
    }

    #[test]
    fn maps_a_worktree_to_its_workspace() {
        let roots = roots(&[("ws-1", "/work/one")]);
        assert_eq!(
            workspace_for_path(&roots, Path::new("/work/one/aciddog/.tree/t-abc")),
            Some("ws-1")
        );
    }

    #[test]
    fn leaves_an_unrelated_cwd_unmapped() {
        let roots = roots(&[("ws-1", "/work/one")]);
        assert_eq!(workspace_for_path(&roots, Path::new("/tmp/scratch")), None);
        // A sibling directory sharing a name prefix is not inside the root.
        assert_eq!(workspace_for_path(&roots, Path::new("/work/oneext")), None);
    }

    #[test]
    fn the_longest_matching_root_wins() {
        let roots = roots(&[("outer", "/work"), ("inner", "/work/one")]);
        assert_eq!(
            workspace_for_path(&roots, Path::new("/work/one/repo")),
            Some("inner")
        );
        assert_eq!(
            workspace_for_path(&roots, Path::new("/work/other")),
            Some("outer")
        );
    }

    fn board(id: &str, workspace: &str, name: &str) -> BoardRow {
        BoardRow {
            id: id.into(),
            workspace: workspace.into(),
            name: name.into(),
        }
    }

    fn cols(pairs: &[(&str, u32)]) -> Vec<ColumnRow> {
        pairs
            .iter()
            .map(|(id, order)| ColumnRow {
                id: (*id).into(),
                order: *order,
            })
            .collect()
    }

    fn task(board: &str, column: &str) -> TaskRow {
        TaskRow {
            board: board.into(),
            column: column.into(),
            assignee: None,
            blocked: None,
            questions: Vec::new(),
            queued_at: None,
        }
    }

    #[test]
    fn the_rightmost_column_is_done() {
        let boards = vec![board("b1", "ws-1", "Main")];
        let mut columns = HashMap::new();
        // Deliberately out of order: `order`, not position, picks the column.
        columns.insert("b1".to_string(), cols(&[("done", 9), ("todo", 0)]));
        let tasks = vec![task("b1", "todo"), task("b1", "done"), task("b1", "done")];
        let out = bucket_boards(&boards, &columns, &tasks, &HashSet::new());
        assert_eq!(out[0].active, 1);
        assert_eq!(out[0].done, 2);
        assert_eq!(out[0].waiting, 1);
    }

    #[test]
    fn a_board_without_columns_counts_everything_active() {
        let boards = vec![board("b1", "ws-1", "Main")];
        let tasks = vec![task("b1", "todo")];
        let out = bucket_boards(&boards, &HashMap::new(), &tasks, &HashSet::new());
        assert_eq!((out[0].active, out[0].done, out[0].waiting), (1, 0, 1));
    }

    #[test]
    fn buckets_apply_in_priority_order_and_sum_to_active() {
        let boards = vec![board("b1", "ws-1", "Main")];
        let mut columns = HashMap::new();
        columns.insert("b1".to_string(), cols(&[("todo", 0), ("done", 1)]));
        let online: HashSet<String> = ["a-online".to_string()].into_iter().collect();
        let mut blocked_flag = task("b1", "todo");
        blocked_flag.blocked = Some(json!({"reason": "needs a human"}));
        // Blocked wins over queued *and* over an online assignee.
        blocked_flag.queued_at = Some("2026-07-29T00:00:00Z".into());
        blocked_flag.assignee = Some("a-online".into());
        let mut unanswered = task("b1", "todo");
        unanswered.questions = vec![QuestionRow { answer: None }];
        let mut answered_and_queued = task("b1", "todo");
        answered_and_queued.questions = vec![QuestionRow {
            answer: Some(json!({"selected": ["yes"]})),
        }];
        // Queued wins over an online assignee.
        answered_and_queued.queued_at = Some("2026-07-29T00:00:00Z".into());
        answered_and_queued.assignee = Some("a-online".into());
        let mut working = task("b1", "todo");
        working.assignee = Some("a-online".into());
        let mut offline_assignee = task("b1", "todo");
        offline_assignee.assignee = Some("a-offline".into());
        let tasks = vec![
            blocked_flag,
            unanswered,
            answered_and_queued,
            working,
            offline_assignee,
            task("b1", "todo"),
            task("b1", "done"),
        ];
        let out = bucket_boards(&boards, &columns, &tasks, &online);
        assert_eq!(out[0].blocked, 2);
        assert_eq!(out[0].queued, 1);
        assert_eq!(out[0].working, 1);
        // Unassigned, plus the one whose assignee is offline.
        assert_eq!(out[0].waiting, 2);
        assert_eq!(out[0].done, 1);
        assert_eq!(out[0].active, 6);
        assert_eq!(
            out[0].active,
            out[0].blocked + out[0].queued + out[0].working + out[0].waiting
        );
    }

    #[test]
    fn a_null_blocked_field_is_not_blocked() {
        let boards = vec![board("b1", "ws-1", "Main")];
        let mut columns = HashMap::new();
        columns.insert("b1".to_string(), cols(&[("todo", 0), ("done", 1)]));
        let mut t = task("b1", "todo");
        t.blocked = Some(serde_json::Value::Null);
        let out = bucket_boards(&boards, &columns, &[t], &HashSet::new());
        assert_eq!((out[0].blocked, out[0].waiting), (0, 1));
    }

    #[test]
    fn keeps_a_workspaces_boards_apart() {
        let boards = vec![
            board("ws-1", "ws-1", "Main"),
            board("b-extra", "ws-1", "Review"),
            board("ws-2", "ws-2", "Main"),
        ];
        let mut columns = HashMap::new();
        for id in ["ws-1", "b-extra", "ws-2"] {
            columns.insert(id.to_string(), cols(&[("todo", 0), ("done", 1)]));
        }
        let tasks = vec![
            task("ws-1", "todo"),
            task("b-extra", "todo"),
            task("b-extra", "done"),
            task("ws-2", "done"),
            // A board that vanished between board.list and task.list.
            task("b-gone", "todo"),
        ];
        let out = bucket_boards(&boards, &columns, &tasks, &HashSet::new());
        assert_eq!((out[0].active, out[0].done), (1, 0));
        assert_eq!((out[1].active, out[1].done), (1, 1));
        assert_eq!((out[2].active, out[2].done), (0, 1));
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn the_offline_shape_is_available_false_with_no_boards() {
        let offline = OverviewTasks::default();
        assert!(!offline.available);
        assert!(offline.boards.is_empty());
        let body = serde_json::to_value(&offline).unwrap();
        assert_eq!(body, json!({"available": false, "boards": []}));
    }

    /// The Agents block borrows both halves of the shape the module already
    /// uses: taskd's `available` flag and the resources block's *reason*. The
    /// reason is the half that cannot be dropped — "no sessions" and "we could
    /// not ask" are different claims, and the card renders them differently.
    #[test]
    fn the_unavailable_agent_shape_is_available_false_with_a_reason() {
        let offline = OverviewAgents::default();
        assert!(!offline.available);
        assert!(offline.sessions.is_empty());
        let body = serde_json::to_value(&offline).unwrap();
        assert_eq!(
            body,
            json!({"available": false, "sessions": [], "unavailable": null})
        );
    }

    // --- the route, over a real (if fake-sibling) AppState ---------------------

    /// An `AppState` with one workspace and nothing else installed.
    /// `Config::for_tests` already points `aciddog_run_bin` at `/nonexistent`,
    /// so "the runner is missing" is the *default* here rather than something a
    /// test has to arrange — which is the case #19 classified as a 404 and the
    /// one this route must survive.
    fn state_for(cfg: Config) -> AppState {
        let cfg = Arc::new(cfg);
        std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
        let bus = forge_server::EventBus::new();
        let (sessions, _exit) = crate::sessions::Sessions::new_with_workspace_base(
            cfg.shell.clone(),
            cfg.scrollback_bytes,
            cfg.home.clone(),
            cfg.fs_root.clone(),
            cfg.aciddog_run_bin.clone(),
            // Never a bare name: PATH would resolve it to the real binary.
            "/nonexistent/aciddog-subman".into(),
            cfg.gitcred_dir.clone(),
            bus.clone(),
            cfg.workspaces_dir.clone(),
            false,
        );
        sessions
            .create_workspace(Some("alpha".into()), None)
            .unwrap();
        let (_taskd_tx, taskd_available) = tokio::sync::watch::channel(false);
        AppState {
            cfg: cfg.clone(),
            desktops: crate::desktop::new_tracker(),
            sessions,
            pkg_lock: Arc::new(tokio::sync::Mutex::new(())),
            subman_lock: Arc::new(tokio::sync::Mutex::new(())),
            git_locks: crate::gitrepo::GitLocks::default(),
            taskd_available,
            agent_supervisor: Arc::new(tokio::sync::Mutex::new(Default::default())),
            agent_supervisor_notify: Arc::new(tokio::sync::Notify::new()),
            script_runs: Arc::new(tokio::sync::Mutex::new(Default::default())),
            runner_config_lock: Arc::new(tokio::sync::Mutex::new(())),
            tests: crate::testrunner::TestRuns::new(cfg.clone(), bus.clone()),
            crons: crate::cron::CronRuntime::default(),
            api_tokens: crate::apigrant::ApiTokens::ephemeral(),
            updates: crate::selfupdate::UpdateRuns::new(cfg.clone(), bus.clone()),
            cpu_sampler: CpuTracker::default(),
        }
    }

    /// A task daemon with one board holding one active and one done card, so
    /// "the Tasks block is still populated" is a number and not just a flag.
    fn fake_taskd(cfg: &Config, siblings: &Siblings) {
        siblings.daemon(cfg, Daemon::Task, |request| {
            let result = match request["method"].as_str().unwrap_or_default() {
                "board.list" => {
                    json!({"boards": [{"id": "b1", "workspace": "ws", "name": "Main"}]})
                }
                "column.list" => {
                    json!({"columns": [{"id": "todo", "order": 0}, {"id": "done", "order": 1}]})
                }
                "task.list" => json!({"tasks": [
                    {"board": "b1", "column": "todo"},
                    {"board": "b1", "column": "done"},
                ]}),
                "agent.list" => json!({"agents": []}),
                other => panic!("unscripted taskd call: {other}"),
            };
            vec![json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string()]
        });
    }

    async fn get_overview(state: AppState) -> Overview {
        let Json(body) = overview_handler(AuthUser(Caller::User), State(state))
            .await
            .expect("the dashboard route must answer, not fail");
        body
    }

    /// The witness this whole change exists for: `runner_sessions_all` used to
    /// be `?`d, so an aciddog-web installed without the runner answered 404 for
    /// the *entire* dashboard — Tasks, Resources and the subscription cards
    /// included — which is precisely the failure mode the taskd and resources
    /// paths are built to avoid.
    #[tokio::test]
    async fn a_missing_runner_leaves_the_rest_of_the_overview_standing() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let cfg = crate::config::testing::config(&root);
        let siblings = Siblings::new(&cfg);
        fake_taskd(&cfg, &siblings);
        let body = get_overview(state_for(cfg)).await;

        assert!(!body.agents.available);
        assert!(body.agents.sessions.is_empty());
        let reason = body.agents.unavailable.expect("a reason, not just a flag");
        assert!(
            reason.contains("aciddog-run"),
            "the reason must name what is missing: {reason}"
        );

        // Everything the `?` used to take down with it.
        assert_eq!(body.workspaces.len(), 1);
        assert!(body.tasks.available);
        assert_eq!(body.tasks.boards.len(), 1);
        assert_eq!(
            (body.tasks.boards[0].active, body.tasks.boards[0].done),
            (1, 1)
        );
        // The resources block reports a number or says why it cannot — the one
        // thing it may not do is go absent because a sibling block failed.
        assert!(
            body.resources.memory.is_some() || !body.resources.unavailable.is_empty(),
            "the resources block reported neither a metric nor a reason"
        );
    }

    /// A runner that ran and refused is the same class of event as one that is
    /// not installed — #19 gave the two different HTTP statuses, and both of
    /// those statuses used to be the whole route's.
    #[tokio::test]
    async fn a_runner_that_fails_is_a_reason_on_the_card_not_a_dead_route() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::testing::config(&root);
        let siblings = Siblings::new(&cfg);
        siblings.install(
            &mut cfg,
            "aciddog-run",
            &[Answer::fail("sessions --json", "registry is locked\n", 1)],
        );
        fake_taskd(&cfg, &siblings);
        let body = get_overview(state_for(cfg)).await;

        assert!(!body.agents.available);
        let reason = body.agents.unavailable.expect("a reason, not just a flag");
        assert!(
            reason.contains("registry is locked"),
            "the runner's own words: {reason}"
        );
        assert!(body.tasks.available);
    }

    /// The other side of the same flag, and the one that keeps `available`
    /// honest: a runner that answers reports `true` with its sessions mapped —
    /// while a taskd that is down degrades on its own, in the same response.
    #[tokio::test]
    async fn a_working_runner_reports_its_sessions_while_taskd_is_down() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::testing::config(&root);
        let siblings = Siblings::new(&cfg);
        let workspaces_dir = cfg.workspaces_dir.clone();
        let cwd = workspaces_dir.join("alpha");
        let sessions = json!({"sessions": [{
            "pid": 4242,
            "harness": "claude",
            "cwd": cwd,
            "started_at": "2026-07-30T00:00:00Z",
            "state": "working",
            "attachments": null,
        }]});
        siblings.install(
            &mut cfg,
            "aciddog-run",
            &[Answer::ok("sessions --json", sessions.to_string())],
        );
        // No fake_taskd: `cfg.taskd_sock` names a socket nothing is serving.
        let state = state_for(cfg);
        let workspace_id = state.sessions.snapshot().workspaces[0].id.clone();
        let body = get_overview(state).await;

        assert!(body.agents.available);
        assert!(body.agents.unavailable.is_none());
        assert_eq!(body.agents.sessions.len(), 1);
        assert_eq!(body.agents.sessions[0].pid, 4242);
        assert_eq!(
            body.agents.sessions[0].workspace_id.as_deref(),
            Some(workspace_id.as_str())
        );
        assert!(!body.tasks.available);
        assert!(body.tasks.boards.is_empty());
    }
}
