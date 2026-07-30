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
//! held to the same contract, per metric.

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

#[derive(Debug, Serialize)]
pub struct Overview {
    pub workspaces: Vec<OverviewWorkspace>,
    pub agents: Vec<OverviewAgent>,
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
    let sessions = crate::routes::runner_sessions_all(&state).await?;
    let agents = sessions
        .into_iter()
        .map(|s| {
            let cwd = std::fs::canonicalize(&s.cwd).unwrap_or_else(|_| PathBuf::from(&s.cwd));
            OverviewAgent {
                workspace_id: workspace_for_path(&roots, &cwd).map(str::to_owned),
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
        .collect();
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
        // Note the absence of a `?` above: unlike `runner_sessions_all`, no
        // resource read may fail the route. Each one degrades to "unavailable"
        // on its own so an unreadable `/proc` cannot blank the cards next to it.
        resources,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
