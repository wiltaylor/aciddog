use super::*;
use crate::model::{
    ACTOR_SYSTEM, ACTOR_USER, AgentStatus, DEFAULT_BOARD_NAME, DefaultColumn, DefaultTag,
    MailboxStatus, QuestionKind,
};

fn store() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
    (tmp, store)
}

/// A store with board "ws1" already seeded.
fn store_ws1() -> (tempfile::TempDir, Store) {
    let (tmp, mut s) = store();
    s.ensure_board("ws1").unwrap();
    s.commit().unwrap();
    (tmp, s)
}

#[test]
fn boards_seed_from_defaults_and_persist() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    let mut s = Store::load_or_init(&path).unwrap();
    assert!(s.columns("ws1").is_empty());
    s.ensure_board("ws1").unwrap();
    let cols = s.columns("ws1");
    assert_eq!(cols.len(), 5);
    assert_eq!(cols[0].name, "Backlog");
    assert_eq!(s.done_column("ws1").unwrap().id, cols[4].id);
    assert_eq!(cols[4].name, "Done");
    // Idempotent.
    s.ensure_board("ws1").unwrap();
    assert_eq!(s.columns("ws1").len(), 5);
    let t = s
        .create_task("ws1", "hello", String::new(), None, None)
        .unwrap();
    assert_eq!(t.column, cols[0].id);
    assert_eq!(t.board, "ws1");
    let events = s.commit().unwrap();
    assert_eq!(events[0].kind, "board.created");
    assert_eq!(events.last().unwrap().kind, "task.created");
    // Reload sees everything.
    let s2 = Store::load_or_init(&path).unwrap();
    assert_eq!(s2.tasks().len(), 1);
    assert_eq!(s2.columns("ws1").len(), 5);
}

#[test]
fn incompatible_state_file_is_backed_up() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    std::fs::write(&path, r#"{"version":1,"seq":9,"columns":[]}"#).unwrap();
    let s = Store::load_or_init(&path).unwrap();
    assert_eq!(s.seq(), 0, "fresh state");
    assert!(tmp.path().join("state.json.bak").exists());
}

#[test]
fn boards_are_isolated_and_deletable() {
    let (_tmp, mut s) = store_ws1();
    s.ensure_board("ws2").unwrap();
    let t1 = s
        .create_task("ws1", "one", String::new(), None, None)
        .unwrap();
    let t2 = s
        .create_task("ws2", "two", String::new(), None, None)
        .unwrap();
    // Columns are per-board: ws1's column ids don't resolve on ws2.
    assert!(s.resolve_column("ws2", &t1.column).is_none());
    // Cross-board move rejected (column not on task's board).
    assert!(matches!(
        s.move_task(&t1.id, &t2.column).unwrap_err(),
        StoreError::NotFound(_)
    ));
    // Delete cascades.
    s.delete_board("ws1").unwrap();
    assert!(s.task(&t1.id).is_none());
    assert!(s.columns("ws1").is_empty());
    assert!(s.task(&t2.id).is_some(), "other board untouched");
    // Recreating reseeds fresh columns.
    s.ensure_board("ws1").unwrap();
    assert_eq!(s.columns("ws1").len(), 5);
}

#[test]
fn movement_follows_transitions() {
    let (_tmp, mut s) = store_ws1();
    let t = s
        .create_task("ws1", "a", String::new(), None, None)
        .unwrap();
    // Adjacent default: Backlog can reach Ready, not Done.
    let err = s.move_task(&t.id, "Done").unwrap_err();
    let StoreError::Conflict(msg) = err else {
        panic!("expected Conflict");
    };
    assert!(msg.contains("Ready"), "lists allowed destinations: {msg}");
    s.move_task(&t.id, "Ready").unwrap();
    // And back (previous neighbor is allowed too).
    s.move_task(&t.id, "Backlog").unwrap();
    // An explicit transition list overrides adjacency.
    let backlog = s.resolve_column("ws1", "Backlog").unwrap().id.clone();
    let done = s.resolve_column("ws1", "Done").unwrap().id.clone();
    s.update_column(
        &backlog,
        UpdateColumnParams {
            transitions: Some(Some(vec![done.clone()])),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        s.move_task(&t.id, "Ready").is_err(),
        "no longer adjacent-legal"
    );
    s.move_task(&t.id, &done).unwrap();
    assert_eq!(s.task(&t.id).unwrap().column, done);
    // Clearing the list restores adjacency.
    s.update_column(
        &backlog,
        UpdateColumnParams {
            transitions: Some(None),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s.column(&backlog).unwrap().transitions, None);
    // Transition validation: self and cross-board ids are refused.
    assert!(
        s.update_column(
            &backlog,
            UpdateColumnParams {
                transitions: Some(Some(vec![backlog.clone()])),
                ..Default::default()
            }
        )
        .is_err()
    );
    s.ensure_board("ws2").unwrap();
    let other = s.columns("ws2")[0].id.clone();
    assert!(
        s.update_column(
            &backlog,
            UpdateColumnParams {
                transitions: Some(Some(vec![other])),
                ..Default::default()
            }
        )
        .is_err()
    );
    // Deleting a column scrubs it from explicit lists.
    let ready = s.resolve_column("ws1", "Ready").unwrap().id.clone();
    let review = s.resolve_column("ws1", "Review").unwrap().id.clone();
    s.update_column(
        &backlog,
        UpdateColumnParams {
            transitions: Some(Some(vec![ready.clone(), review.clone()])),
            ..Default::default()
        },
    )
    .unwrap();
    s.delete_column(&review).unwrap();
    assert_eq!(
        s.column(&backlog).unwrap().transitions,
        Some(vec![ready.clone()])
    );
}

#[test]
fn rightmost_column_is_done() {
    let (_tmp, mut s) = store_ws1();
    let done = s.done_column("ws1").unwrap();
    assert_eq!(done.name, "Done");
    // complete_task walks through move_task, so transitions apply: a
    // Review card can complete (Done is adjacent), a Backlog card cannot.
    let t = s
        .create_task("ws1", "a", String::new(), None, Some("Review"))
        .unwrap();
    s.complete_task(&t.id).unwrap();
    assert_eq!(s.task(&t.id).unwrap().column, done.id);
    let b = s
        .create_task("ws1", "b", String::new(), None, Some("Backlog"))
        .unwrap();
    assert!(matches!(
        s.complete_task(&b.id).unwrap_err(),
        StoreError::Conflict(_)
    ));
    // Appending a column shifts done-ness to it.
    let shipped = s
        .create_column(CreateColumnParams {
            board: "ws1",
            name: "Shipped",
            after: None,
            description: String::new(),
            transitions: None,
            agent: None,
            script: None,
            max_tasks: None,
        })
        .unwrap();
    assert_eq!(s.done_column("ws1").unwrap().id, shipped.id);
    assert_ne!(s.done_column("ws1").unwrap().id, done.id);
}

#[test]
fn last_column_cannot_be_deleted() {
    let (_tmp, mut s) = store();
    s.set_default_columns(vec![DefaultColumn {
        name: "Only".into(),
        description: String::new(),
    }])
    .unwrap();
    s.ensure_board("ws1").unwrap();
    let only = s.columns("ws1")[0].id.clone();
    assert!(matches!(
        s.delete_column(&only).unwrap_err(),
        StoreError::Conflict(_)
    ));
}

#[test]
fn reassign_moves_subtree_and_clears_assignment() {
    let (_tmp, mut s) = store_ws1();
    s.register_agent(RegisterAgentParams {
        name: Some("dev"),
        workspace: Some("ws1".into()),
        run_pid: Some(1),
        ..Default::default()
    })
    .unwrap();
    let root = s
        .create_task("ws1", "root", String::new(), None, None)
        .unwrap();
    let child = s
        .create_task("ws1", "child", String::new(), Some(root.id.clone()), None)
        .unwrap();
    s.assign_task(&root.id, "dev").unwrap();
    // Target board auto-created.
    let moved = s.reassign_task(&root.id, "ws2", ACTOR_USER).unwrap();
    assert_eq!(moved.board, "ws2");
    assert!(moved.assignee.is_none());
    assert_eq!(moved.column, s.columns("ws2")[0].id);
    assert!(
        moved
            .worklog
            .iter()
            .any(|w| w.text.contains("reassigned from board 'ws1'"))
    );
    let child = s.task(&child.id).unwrap();
    assert_eq!(child.board, "ws2");
    assert_eq!(child.parent.as_deref(), Some(root.id.as_str()));
    // Same-board reassign is a no-op.
    let again = s.reassign_task(&root.id, "ws2", ACTOR_USER).unwrap();
    assert_eq!(again.updated_at, moved.updated_at);
}

#[test]
fn defaults_roundtrip_and_seed_new_boards() {
    let (_tmp, mut s) = store();
    s.set_default_columns(vec![
        DefaultColumn {
            name: "Now".into(),
            description: "Being worked".into(),
        },
        DefaultColumn {
            name: "Later".into(),
            description: String::new(),
        },
    ])
    .unwrap();
    s.ensure_board("ws9").unwrap();
    let cols = s.columns("ws9");
    assert_eq!(cols.len(), 2);
    assert_eq!(cols[0].name, "Now");
    assert_eq!(cols[0].description, "Being worked");
    // Validation.
    assert!(s.set_default_columns(vec![]).is_err());
    assert!(
        s.set_default_columns(vec![
            DefaultColumn {
                name: "A".into(),
                description: String::new()
            },
            DefaultColumn {
                name: "a".into(),
                description: String::new()
            },
        ])
        .is_err(),
        "case-insensitive duplicate"
    );
}

#[test]
fn agent_identity_is_name_and_workspace() {
    let (_tmp, mut s) = store_ws1();
    s.ensure_board("ws2").unwrap();
    let a1 = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    let a2 = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws2".into()),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(a1.id, a2.id, "same name, different workspaces");
    // Re-register upserts the same record.
    let again = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(again.id, a1.id);
    // Ambiguous bare-name resolution is a conflict…
    assert!(matches!(
        s.resolve_agent("dev").unwrap_err(),
        StoreError::Conflict(_)
    ));
    // …but assignment scoped to a board resolves.
    let t = s
        .create_task("ws1", "a", String::new(), None, None)
        .unwrap();
    let assigned = s.assign_task(&t.id, "dev").unwrap();
    assert_eq!(assigned.assignee.as_deref(), Some(a1.id.as_str()));
    // Assigning an agent from another workspace is refused.
    s.unassign_task(&t.id).unwrap();
    assert!(matches!(
        s.assign_task(&t.id, &a2.id).unwrap_err(),
        StoreError::Invalid(_)
    ));
    // Unscoped agents are assignable anywhere.
    s.register_agent(RegisterAgentParams {
        name: Some("roamer"),
        ..Default::default()
    })
    .unwrap();
    s.assign_task(&t.id, "roamer").unwrap();
}

#[test]
fn a_live_incumbent_keeps_its_session_facts() {
    let (_tmp, mut s) = store_ws1();
    let live = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            harness: Some("claude".into()),
            cwd: Some("/home/live".into()),
            run_pid: Some(4242),
            run_socket: Some("/run/live.sock".into()),
            ..Default::default()
        })
        .unwrap();
    // The route the rpc layer probes is the one this register resolves to.
    assert_eq!(
        s.registered_route(None, Some("dev"), Some("ws1")),
        Some((4242, Some("/run/live.sock".into())))
    );
    assert_eq!(
        s.registered_route(Some(&live.id), None, None),
        s.registered_route(None, Some("dev"), Some("ws1")),
    );
    // Identity by name is (name, workspace), and an unknown key has no route.
    assert_eq!(s.registered_route(None, Some("dev"), None), None);
    assert_eq!(s.registered_route(None, Some("nobody"), Some("ws1")), None);

    // A stray re-registering by id with the incumbent proven live: the
    // registration lands, the session facts do not.
    let after = s
        .register_agent(RegisterAgentParams {
            id: Some(&live.id),
            harness: Some("codex".into()),
            cwd: Some("/tmp/stray".into()),
            run_pid: Some(9999),
            run_socket: Some("/tmp/stray/stray.sock".into()),
            incumbent_route_live: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(after.id, live.id);
    assert_eq!(after.status, AgentStatus::Online);
    assert_eq!(after.run_pid, Some(4242));
    assert_eq!(after.run_socket.as_deref(), Some("/run/live.sock"));
    assert_eq!(after.cwd.as_deref(), Some("/home/live"));
    assert_eq!(after.harness.as_deref(), Some("claude"));
    // A workspace move still applies — only the "which process" facts are held.
    let moved = s
        .register_agent(RegisterAgentParams {
            id: Some(&live.id),
            workspace: Some("ws2".into()),
            run_pid: Some(9999),
            incumbent_route_live: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(moved.workspace.as_deref(), Some("ws2"));
    assert_eq!(moved.run_pid, Some(4242));

    // Without the flag (dead incumbent, or the same session) the route moves:
    // reconnect after a crash must keep working.
    let taken = s
        .register_agent(RegisterAgentParams {
            id: Some(&live.id),
            harness: Some("codex".into()),
            cwd: Some("/home/next".into()),
            run_pid: Some(9999),
            run_socket: Some("/run/next.sock".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(taken.run_pid, Some(9999));
    assert_eq!(taken.run_socket.as_deref(), Some("/run/next.sock"));
    assert_eq!(taken.cwd.as_deref(), Some("/home/next"));
    assert_eq!(taken.harness.as_deref(), Some("codex"));
}

#[test]
fn task_registration_honours_the_live_incumbent() {
    let (_tmp, mut s) = store_ws1();
    let task = s
        .create_task("ws1", "owned", String::new(), None, None)
        .unwrap();
    let live = s
        .register_agent_for_task(RegisterAgentForTaskParams {
            id: None,
            name: Some("worker-t-1"),
            workspace: "ws1".into(),
            harness: Some("claude".into()),
            cwd: Some("/home/live".into()),
            run_pid: Some(4242),
            run_socket: Some("/run/live.sock".into()),
            task_id: &task.id,
            definition: Some("worker".into()),
            incumbent_route_live: false,
        })
        .unwrap();
    let other = s
        .create_task("ws1", "second", String::new(), None, None)
        .unwrap();
    // A stray inheriting the id (and a ticket) still claims the ticket, but
    // leaves the route — and the definition — pointing at the live session.
    let after = s
        .register_agent_for_task(RegisterAgentForTaskParams {
            id: Some(&live.id),
            name: None,
            workspace: "ws1".into(),
            harness: Some("codex".into()),
            cwd: Some("/tmp/stray".into()),
            run_pid: Some(9999),
            run_socket: Some("/tmp/stray/stray.sock".into()),
            task_id: &other.id,
            definition: Some("stray".into()),
            incumbent_route_live: true,
        })
        .unwrap();
    assert_eq!(after.run_pid, Some(4242));
    assert_eq!(after.run_socket.as_deref(), Some("/run/live.sock"));
    assert_eq!(after.cwd.as_deref(), Some("/home/live"));
    assert_eq!(after.definition.as_deref(), Some("worker"));
    assert_eq!(
        s.task(&other.id).unwrap().assignee.as_deref(),
        Some(live.id.as_str()),
        "the ticket claim still happens"
    );
}

#[test]
fn board_snapshot_scopes_agents_and_tasks() {
    let (_tmp, mut s) = store_ws1();
    s.ensure_board("ws2").unwrap();
    s.register_agent(RegisterAgentParams {
        name: Some("one"),
        workspace: Some("ws1".into()),
        ..Default::default()
    })
    .unwrap();
    s.register_agent(RegisterAgentParams {
        name: Some("two"),
        workspace: Some("ws2".into()),
        ..Default::default()
    })
    .unwrap();
    s.register_agent(RegisterAgentParams {
        name: Some("free"),
        ..Default::default()
    })
    .unwrap();
    s.create_task("ws2", "other", String::new(), None, None)
        .unwrap();
    let b = s.board("ws1").unwrap();
    assert_eq!(b["board"]["id"], "ws1");
    assert_eq!(b["tasks"].as_array().unwrap().len(), 0);
    let names: Vec<&str> = b["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["one", "free"]);
}

#[test]
fn column_crud_scoped_to_board() {
    let (_tmp, mut s) = store_ws1();
    s.ensure_board("ws2").unwrap();
    let col = s
        .create_column(CreateColumnParams {
            board: "ws1",
            name: "Blocked",
            after: Some("Ready"),
            description: "Needs a human".into(),
            transitions: None,
            agent: None,
            script: None,
            max_tasks: None,
        })
        .unwrap();
    assert_eq!(col.order, 2); // after Ready
    let names: Vec<String> = s.columns("ws1").iter().map(|c| c.name.clone()).collect();
    assert_eq!(
        names,
        vec![
            "Backlog",
            "Ready",
            "Blocked",
            "In Progress",
            "Review",
            "Done"
        ]
    );
    // ws2 untouched.
    assert_eq!(s.columns("ws2").len(), 5);
    // Same name is fine on another board.
    s.create_column(CreateColumnParams {
        board: "ws2",
        name: "Blocked",
        after: None,
        description: String::new(),
        transitions: None,
        agent: None,
        script: None,
        max_tasks: None,
    })
    .unwrap();
    // Duplicate within the board is not.
    assert!(matches!(
        s.create_column(CreateColumnParams {
            board: "ws1",
            name: "blocked",
            after: None,
            description: String::new(),
            transitions: None,
            agent: None,
            script: None,
            max_tasks: None,
        })
        .unwrap_err(),
        StoreError::Conflict(_)
    ));
    // Reorder: move Blocked to the front.
    s.update_column(
        &col.id,
        UpdateColumnParams {
            order: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let names: Vec<String> = s.columns("ws1").iter().map(|c| c.name.clone()).collect();
    assert_eq!(
        names,
        vec![
            "Blocked",
            "Backlog",
            "Ready",
            "In Progress",
            "Review",
            "Done"
        ]
    );
    // Description edit.
    let updated = s
        .update_column(
            &col.id,
            UpdateColumnParams {
                description: Some("Waiting on a human".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.description, "Waiting on a human");
    // Occupied columns can't be deleted.
    let t = s
        .create_task("ws1", "x", String::new(), None, Some("Blocked"))
        .unwrap();
    assert!(matches!(
        s.delete_column(&col.id).unwrap_err(),
        StoreError::Conflict(_)
    ));
    s.delete_task(&t.id, false).unwrap();
    s.delete_column(&col.id).unwrap();
}

#[test]
fn subtasks_block_delete_unless_recursive() {
    let (_tmp, mut s) = store_ws1();
    let parent = s
        .create_task("ws1", "p", String::new(), None, None)
        .unwrap();
    s.create_task("ws1", "c", String::new(), Some(parent.id.clone()), None)
        .unwrap();
    assert!(matches!(
        s.delete_task(&parent.id, false).unwrap_err(),
        StoreError::Conflict(_)
    ));
    s.delete_task(&parent.id, true).unwrap();
    assert!(s.tasks().is_empty());
    // Cross-board parenting is rejected at creation.
    s.ensure_board("ws2").unwrap();
    let p2 = s
        .create_task("ws2", "p2", String::new(), None, None)
        .unwrap();
    assert!(
        s.create_task("ws1", "c2", String::new(), Some(p2.id), None)
            .is_err()
    );
}

#[test]
fn mail_flow() {
    let (_tmp, mut s) = store();
    let agent = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            ..Default::default()
        })
        .unwrap();
    let msg = s.send_mail("user", &agent.id, None, "hello").unwrap();
    assert_eq!(s.list_mail(&agent.id, true).len(), 1);
    assert_eq!(s.unread_counts().get(&agent.id), Some(&1));
    s.send_mail(&agent.id, "user", None, "hi back").unwrap();
    assert_eq!(s.thread(&agent.id).len(), 2);
    s.ack_mail(std::slice::from_ref(&msg.id)).unwrap();
    assert!(s.list_mail(&agent.id, true).is_empty());
    // Unknown recipient is rejected.
    assert!(matches!(
        s.send_mail("user", "a-nope", None, "x").unwrap_err(),
        StoreError::NotFound(_)
    ));
    // Prune removes acked mail with an old cutoff of 0 days.
    let removed = s.prune_mail(0).unwrap();
    assert_eq!(removed, 1);
}

#[test]
fn definition_mailboxes_archive_and_assignment_notice_is_atomic() {
    let (_tmp, mut s) = store_ws1();
    let agents = s
        .reconcile_definition_mailboxes("ws1", &["organizer".into(), "worker".into()])
        .unwrap();
    let organizer = agents.iter().find(|a| a.name == "organizer").unwrap();
    assert_eq!(organizer.status, AgentStatus::Offline);
    assert_eq!(organizer.mailbox_status, Some(MailboxStatus::Active));
    let organizer_id = organizer.id.clone();
    let task = s
        .create_task("ws1", "plan work", String::new(), None, None)
        .unwrap();
    let (assigned, notice) = s
        .assign_task_with_notice(&task.id, &organizer_id, "show the ticket")
        .unwrap();
    assert_eq!(assigned.assignee.as_deref(), Some(organizer_id.as_str()));
    assert_eq!(notice.task.as_deref(), Some(task.id.as_str()));
    assert_eq!(s.list_mail(&organizer_id, true).len(), 1);

    let agents = s
        .reconcile_definition_mailboxes("ws1", &["worker".into()])
        .unwrap();
    assert_eq!(
        agents
            .iter()
            .find(|a| a.id == organizer_id)
            .unwrap()
            .mailbox_status,
        Some(MailboxStatus::Archived)
    );
    assert!(matches!(
        s.send_mail(ACTOR_USER, &organizer_id, None, "hello")
            .unwrap_err(),
        StoreError::Invalid(_)
    ));
}

#[test]
fn task_tags_validate_and_delete_cleanly() {
    let (_tmp, mut s) = store_ws1();
    let tag = s.create_tag("ws1", "Bug", "red").unwrap();
    let task = s
        .create_task_with_metadata(CreateTaskParams {
            board: "ws1",
            title: "fix it",
            description: String::new(),
            parent: None,
            column: None,
            repository: Some("aciddog".into()),
            tags: vec![tag.id.clone()],
        })
        .unwrap();
    assert_eq!(task.repository.as_deref(), Some("aciddog"));
    assert_eq!(task.worktree.as_deref(), Some(task.id.as_str()));
    assert_eq!(task.tags, vec![tag.id.clone()]);
    s.delete_tag(&tag.id).unwrap();
    assert!(s.task(&task.id).unwrap().tags.is_empty());
    assert_eq!(s.reconcile_repositories("ws1", &[]).unwrap(), 1);
    assert_eq!(s.task(&task.id).unwrap().repository, None);
    assert_eq!(s.task(&task.id).unwrap().worktree, None);

    let plain = s
        .create_task("ws1", "plain", String::new(), None, None)
        .unwrap();
    let assigned = s
        .update_task(&plain.id, None, None, Some(Some("aciddog".into())), None)
        .unwrap();
    assert_eq!(assigned.worktree.as_deref(), Some(plain.id.as_str()));
}

#[test]
fn defaults_seed_tags_and_reassign_maps_by_name() {
    let (_tmp, mut s) = store();
    s.set_default_tags(vec![DefaultTag {
        name: "Backend".into(),
        color: "blue".into(),
    }])
    .unwrap();
    s.ensure_board("ws1").unwrap();
    s.ensure_board("ws2").unwrap();
    let source = s.tags("ws1").remove(0);
    let target = s.tags("ws2").remove(0);
    let task = s
        .create_task_with_metadata(CreateTaskParams {
            board: "ws1",
            title: "move me",
            description: String::new(),
            parent: None,
            column: None,
            repository: Some("repo-a".into()),
            tags: vec![source.id],
        })
        .unwrap();
    let moved = s.reassign_task(&task.id, "ws2", ACTOR_USER).unwrap();
    assert_eq!(moved.repository, None);
    assert_eq!(moved.worktree, None);
    assert_eq!(moved.tags, vec![target.id]);
}

#[test]
fn extra_boards_share_the_workspace() {
    let (_tmp, mut s) = store_ws1();
    let extra = s.create_board("ws1", "Release Flow").unwrap();
    assert!(extra.id.starts_with("b-"));
    assert_eq!(extra.workspace, "ws1");
    assert_eq!(s.columns(&extra.id).len(), 5, "seeded from defaults");
    // Board list: default first, both on ws1.
    let boards = s.boards(Some("ws1"));
    assert_eq!(boards.len(), 2);
    assert_eq!(boards[0].id, "ws1");
    assert_eq!(boards[0].name, DEFAULT_BOARD_NAME);
    // Duplicate names within a workspace are refused; other workspaces ok.
    assert!(matches!(
        s.create_board("ws1", "release flow").unwrap_err(),
        StoreError::Conflict(_)
    ));
    s.ensure_board("ws2").unwrap();
    s.create_board("ws2", "Release Flow").unwrap();
    // Rename.
    let renamed = s.rename_board(&extra.id, "Ship It").unwrap();
    assert_eq!(renamed.name, "Ship It");
    // A workspace agent is assignable on the extra board too.
    s.register_agent(RegisterAgentParams {
        name: Some("dev"),
        workspace: Some("ws1".into()),
        ..Default::default()
    })
    .unwrap();
    let t = s
        .create_task(&extra.id, "on extra", String::new(), None, None)
        .unwrap();
    let assigned = s.assign_task(&t.id, "dev").unwrap();
    assert!(assigned.assignee.is_some());
    // The extra board's snapshot carries the workspace agents.
    let snap = s.board(&extra.id).unwrap();
    assert_eq!(snap["board"]["workspace"], "ws1");
    assert_eq!(snap["board"]["name"], "Ship It");
    assert!(
        snap["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "dev")
    );
    // Stale b- ids never resurrect lazily.
    assert!(matches!(
        s.ensure_board("b-deadbeef0000").unwrap_err(),
        StoreError::NotFound(_)
    ));
    // Workspace cascade removes every board (and their tasks).
    let deleted = s.delete_workspace_boards("ws1").unwrap();
    assert_eq!(deleted.len(), 2);
    assert!(s.task(&t.id).is_none());
    assert!(s.boards(Some("ws1")).is_empty());
    assert_eq!(s.boards(Some("ws2")).len(), 2, "other workspace untouched");
}

#[test]
fn reassign_between_sibling_boards() {
    let (_tmp, mut s) = store_ws1();
    let extra = s.create_board("ws1", "Flow B").unwrap();
    let t = s
        .create_task("ws1", "move me", String::new(), None, None)
        .unwrap();
    let moved = s.reassign_task(&t.id, &extra.id, ACTOR_USER).unwrap();
    assert_eq!(moved.board, extra.id);
    assert_eq!(moved.column, s.columns(&extra.id)[0].id);
    assert!(moved.assignee.is_none());
    // Reassigning to a nonexistent extra-board id fails instead of
    // creating a phantom workspace.
    assert!(
        s.reassign_task(&t.id, "b-nope00000000", ACTOR_USER)
            .is_err()
    );
}

#[test]
fn column_agent_binding_rides_events() {
    let (_tmp, mut s) = store_ws1();
    s.commit().unwrap();
    // Bind "In Progress" (cols[2]); its neighbor "Ready" is a legal source.
    let col = s
        .update_column(
            &s.columns("ws1")[2].id.clone(),
            UpdateColumnParams {
                agent: Some(Some("worker".into())),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(col.agent.as_deref(), Some("worker"));
    let t = s
        .create_task("ws1", "job", String::new(), None, Some("Ready"))
        .unwrap();
    s.commit().unwrap();
    // Moving into the bound column carries the binding + workspace.
    s.move_task(&t.id, &col.id).unwrap();
    let events = s.commit().unwrap();
    let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
    assert_eq!(moved.payload["column_agent"], "worker");
    assert_eq!(moved.payload["workspace"], "ws1");
    // Moving out carries no binding (Review is unbound).
    s.move_task(&t.id, "Review").unwrap();
    let events = s.commit().unwrap();
    let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
    assert!(moved.payload["column_agent"].is_null());
    // Creating straight into the bound column carries it too.
    let t2 = s
        .create_task("ws1", "job2", String::new(), None, Some(&col.id))
        .unwrap();
    let events = s.commit().unwrap();
    let created = events.iter().find(|e| e.kind == "task.created").unwrap();
    assert_eq!(created.payload["task"]["id"], t2.id);
    assert_eq!(created.payload["column_agent"], "worker");
    // Clearing the binding.
    let col = s
        .update_column(
            &col.id,
            UpdateColumnParams {
                agent: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(col.agent, None);
    // Bad definition names are refused.
    assert!(
        s.update_column(
            &col.id,
            UpdateColumnParams {
                agent: Some(Some("Not Kebab".into())),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn column_script_binding_rides_events_and_is_exclusive() {
    let (_tmp, mut s) = store_ws1();
    s.commit().unwrap();
    let col_id = s.columns("ws1")[2].id.clone();
    let col = s
        .update_column(
            &col_id,
            UpdateColumnParams {
                script: Some(Some("lint".into())),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(col.script.as_deref(), Some("lint"));

    let t = s
        .create_task("ws1", "job", String::new(), None, Some("Ready"))
        .unwrap();
    s.commit().unwrap();
    s.move_task(&t.id, &col.id).unwrap();
    let events = s.commit().unwrap();
    let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
    assert_eq!(moved.payload["column_script"], "lint");
    assert!(moved.payload["column_agent"].is_null());

    let t2 = s
        .create_task("ws1", "job2", String::new(), None, Some(&col.id))
        .unwrap();
    let events = s.commit().unwrap();
    let created = events.iter().find(|e| e.kind == "task.created").unwrap();
    assert_eq!(created.payload["task"]["id"], t2.id);
    assert_eq!(created.payload["column_script"], "lint");

    // Queued entries withhold automation until a WIP slot opens.
    s.update_column(
        &col.id,
        UpdateColumnParams {
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let t3 = s
        .create_task("ws1", "job3", String::new(), None, Some(&col.id))
        .unwrap();
    let events = s.commit().unwrap();
    let created = events.iter().find(|e| e.kind == "task.created").unwrap();
    assert!(created.payload["column_script"].is_null());
    s.move_task(&t.id, "Review").unwrap();
    s.commit().unwrap();
    s.move_task(&t2.id, "Review").unwrap();
    let events = s.commit().unwrap();
    let dequeued = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
    assert_eq!(dequeued.payload["task"]["id"], t3.id);
    assert_eq!(dequeued.payload["column_script"], "lint");

    assert!(
        s.create_column(CreateColumnParams {
            board: "ws1",
            name: "Gated",
            after: None,
            description: String::new(),
            transitions: None,
            agent: Some("worker".into()),
            script: Some("lint".into()),
            max_tasks: None,
        })
        .is_err()
    );
    assert!(
        s.update_column(
            &col.id,
            UpdateColumnParams {
                agent: Some(Some("worker".into())),
                ..Default::default()
            }
        )
        .is_err()
    );

    let col = s
        .update_column(
            &col.id,
            UpdateColumnParams {
                agent: Some(Some("worker".into())),
                script: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(col.agent.as_deref(), Some("worker"));
    assert!(col.script.is_none());
}

#[test]
fn moving_hands_off_assignee() {
    let (_tmp, mut s) = store_ws1();
    s.register_agent(RegisterAgentParams {
        name: Some("dev"),
        workspace: Some("ws1".into()),
        ..Default::default()
    })
    .unwrap();
    let t = s
        .create_task("ws1", "job", String::new(), None, Some("Ready"))
        .unwrap();
    s.assign_task(&t.id, "dev").unwrap();
    s.commit().unwrap();
    // The destination column owns the assignee: moving clears it.
    s.move_task(&t.id, "In Progress").unwrap();
    let task = s.task(&t.id).unwrap();
    assert_eq!(task.assignee, None);
    let events = s.commit().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "task.assigned" && e.payload["task"]["assignee"].is_null()),
        "hand-off emits an unassignment"
    );
}

#[test]
fn wip_overflow_queues_fifo() {
    let (_tmp, mut s) = store_ws1();
    // Limit "In Progress" to 1 and bind an agent so dispatch is visible.
    let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
    s.update_column(
        &doing,
        UpdateColumnParams {
            agent: Some(Some("worker".into())),
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let a = s
        .create_task("ws1", "a", String::new(), None, Some(&doing))
        .unwrap();
    assert_eq!(a.queued_at, None);
    s.commit().unwrap();
    // Overflow entries queue instead of being refused — by create…
    let b = s
        .create_task("ws1", "b", String::new(), None, Some(&doing))
        .unwrap();
    assert!(b.queued_at.is_some());
    let events = s.commit().unwrap();
    let created = events.iter().find(|e| e.kind == "task.created").unwrap();
    assert!(
        created.payload["column_agent"].is_null(),
        "queued entry must not dispatch"
    );
    assert!(events.iter().any(|e| e.kind == "task.queued"));
    // …and by move.
    let c = s
        .create_task("ws1", "c", String::new(), None, Some("Ready"))
        .unwrap();
    let c = s.move_task(&c.id, &doing).unwrap();
    assert!(c.queued_at.is_some());
    s.commit().unwrap();
    // Leaving frees a slot: the oldest queued card (b) dequeues with the
    // dispatch payload a fresh entry would carry.
    s.move_task(&a.id, "Review").unwrap();
    let events = s.commit().unwrap();
    let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
    assert_eq!(dq.payload["task"]["id"], b.id);
    assert_eq!(dq.payload["column_agent"], "worker");
    assert_eq!(dq.payload["workspace"], "ws1");
    assert!(s.task(&b.id).unwrap().queued_at.is_none());
    assert!(s.task(&c.id).unwrap().queued_at.is_some(), "FIFO");
    // Raising (here: clearing) the limit drains the queue.
    s.update_column(
        &doing,
        UpdateColumnParams {
            max_tasks: Some(None),
            ..Default::default()
        },
    )
    .unwrap();
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.dequeued"));
    assert!(s.task(&c.id).unwrap().queued_at.is_none());
    // Zero is rejected.
    assert!(
        s.update_column(
            &doing,
            UpdateColumnParams {
                max_tasks: Some(Some(0)),
                ..Default::default()
            }
        )
        .is_err()
    );
    // Reassign: the subtree lands in the target's first column, entries
    // beyond its free slots queued (root claims the slot first).
    let extra = s.create_board("ws1", "Small").unwrap();
    let first = s.columns(&extra.id)[0].id.clone();
    s.update_column(
        &first,
        UpdateColumnParams {
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let root = s
        .create_task("ws1", "root", String::new(), None, None)
        .unwrap();
    let child = s
        .create_task("ws1", "child", String::new(), Some(root.id.clone()), None)
        .unwrap();
    let moved = s.reassign_task(&root.id, &extra.id, ACTOR_USER).unwrap();
    assert_eq!(moved.queued_at, None);
    assert!(s.task(&child.id).unwrap().queued_at.is_some());
}

#[test]
fn blocked_cards_free_wip_slot_and_reenter_on_unblock() {
    let (_tmp, mut s) = store_ws1();
    let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
    s.update_column(
        &doing,
        UpdateColumnParams {
            agent: Some(Some("worker".into())),
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let a = s
        .create_task("ws1", "a", String::new(), None, Some(&doing))
        .unwrap();
    let b = s
        .create_task("ws1", "b", String::new(), None, Some(&doing))
        .unwrap();
    assert!(b.queued_at.is_some());
    s.commit().unwrap();
    // Blocking the active card frees its slot: the queued card dequeues
    // with the dispatch payload a fresh entry would carry.
    let a = s
        .block_task(&a.id, "waiting on design", ACTOR_USER)
        .unwrap();
    assert!(a.blocked.is_some());
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.blocked"));
    let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
    assert_eq!(dq.payload["task"]["id"], b.id);
    assert_eq!(dq.payload["column_agent"], "worker");
    // Unblocking is a fresh entry: the column is full again (b holds the
    // slot), so the card queues instead of dispatching.
    let a = s.unblock_task(&a.id, ACTOR_USER).unwrap();
    assert!(a.blocked.is_none());
    assert!(a.queued_at.is_some());
    let events = s.commit().unwrap();
    let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
    assert!(
        ub.payload["column_agent"].is_null(),
        "queued re-entry must not dispatch"
    );
    assert!(events.iter().any(|e| e.kind == "task.queued"));
    // The queued re-entry dequeues normally when the slot frees.
    s.move_task(&b.id, "Review").unwrap();
    let events = s.commit().unwrap();
    let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
    assert_eq!(dq.payload["task"]["id"], a.id);
    // With a free slot the unblock dispatches the column binding.
    s.block_task(&a.id, "hold", ACTOR_USER).unwrap();
    s.commit().unwrap();
    let a = s.unblock_task(&a.id, ACTOR_USER).unwrap();
    assert_eq!(a.queued_at, None);
    let events = s.commit().unwrap();
    let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
    assert_eq!(ub.payload["column_agent"], "worker");
    assert_eq!(ub.payload["workspace"], "ws1");
}

#[test]
fn blocked_cards_ride_out_of_flow() {
    let (_tmp, mut s) = store_ws1();
    let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
    s.update_column(
        &doing,
        UpdateColumnParams {
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    // `_a` only exists to occupy the column's single WIP slot.
    let _a = s
        .create_task("ws1", "a", String::new(), None, Some(&doing))
        .unwrap();
    let b = s
        .create_task("ws1", "b", String::new(), None, Some(&doing))
        .unwrap();
    s.commit().unwrap();
    // Blocking a queued card just pulls it out of the queue; the active
    // card's slot is untouched and nothing dequeues.
    let b = s.block_task(&b.id, "later", ACTOR_USER).unwrap();
    assert!(b.queued_at.is_none());
    let events = s.commit().unwrap();
    assert!(!events.iter().any(|e| e.kind == "task.dequeued"));
    // A blocked card moved into a full column neither queues nor takes a
    // slot — blocked survives the move, and the WIP check waits for the
    // unblock.
    let c = s
        .create_task("ws1", "c", String::new(), None, Some("Ready"))
        .unwrap();
    s.block_task(&c.id, "parked", ACTOR_USER).unwrap();
    s.commit().unwrap();
    let c = s.move_task(&c.id, &doing).unwrap();
    assert!(c.blocked.is_some(), "blocked survives the move");
    assert_eq!(c.queued_at, None);
    let events = s.commit().unwrap();
    assert!(!events.iter().any(|e| e.kind == "task.queued"));
    // An assigned card never queues on unblock: it stays active with its
    // assignee (transiently over the limit) and carries no binding.
    let agent = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    s.assign_task(&c.id, &agent.id).unwrap();
    s.commit().unwrap();
    let c = s.unblock_task(&c.id, ACTOR_USER).unwrap();
    assert_eq!(c.queued_at, None);
    assert_eq!(c.assignee.as_deref(), Some(agent.id.as_str()));
    let events = s.commit().unwrap();
    let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
    assert!(ub.payload["column_agent"].is_null());
    assert!(!events.iter().any(|e| e.kind == "task.queued"));
}

#[test]
fn question_block_and_answer_follow_wip_reentry() {
    let (_tmp, mut s) = store_ws1();
    let agent = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
    s.update_column(
        &doing,
        UpdateColumnParams {
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let a = s
        .create_task("ws1", "a", String::new(), None, Some(&doing))
        .unwrap();
    let b = s
        .create_task("ws1", "b", String::new(), None, Some(&doing))
        .unwrap();
    assert!(b.queued_at.is_some());
    s.commit().unwrap();
    // The auto-block frees the slot like a manual block.
    let a = s
        .add_question(&a.id, &agent.id, "How?", QuestionKind::Freetext, vec![])
        .unwrap();
    assert!(a.blocked.is_some());
    let events = s.commit().unwrap();
    let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
    assert_eq!(dq.payload["task"]["id"], b.id);
    // Answering the last question re-enters through the WIP check: the
    // column is full (b took the slot), so the unassigned card queues.
    let q = a.questions[0].id.clone();
    let a = s
        .answer_questions(
            &a.id,
            vec![AnswerInput {
                question: q,
                selected: vec![],
                text: Some("like this".into()),
                follow_up: None,
            }],
            ACTOR_USER,
        )
        .unwrap();
    assert!(a.blocked.is_none());
    assert!(a.queued_at.is_some());
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.unblocked"));
    assert!(events.iter().any(|e| e.kind == "task.queued"));
}

#[test]
fn v2_state_migrates_in_place() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "seq": 7,
            "boards": [{"id": "ws1", "created_at": "2026-01-01T00:00:00Z"}],
            "default_columns": [{"name": "Todo", "status": "todo"}],
            "columns": [{"id": "c-1", "board": "ws1", "name": "Todo", "order": 0, "status": "todo"}],
            "agents": [],
            "tasks": [{
                "id": "t-a1b2c3d4e5f6",
                "board": "ws1",
                "title": "legacy repository task",
                "description": "",
                "column": "c-1",
                "repository": "aciddog",
                "tags": [],
                "worklog": [],
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z"
            }],
            "messages": [],
        }))
        .unwrap(),
    )
    .unwrap();
    let s = Store::load_or_init(&path).unwrap();
    assert_eq!(s.seq(), 7, "state kept, not reset");
    assert!(!path.with_extension("json.bak").exists());
    let boards = s.boards(Some("ws1"));
    assert_eq!(boards.len(), 1);
    assert_eq!(boards[0].workspace, "ws1");
    assert_eq!(boards[0].name, DEFAULT_BOARD_NAME);
    assert_eq!(s.columns("ws1")[0].agent, None);
    assert_eq!(
        s.task("t-a1b2c3d4e5f6").unwrap().worktree.as_deref(),
        Some("t-a1b2c3d4e5f6")
    );
}

#[test]
fn v5_chats_migrate_from_mailbox_ids_to_definition_names() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 5,
            "seq": 3,
            "boards": [{"id": "ws1", "workspace": "ws1", "name": "Main",
                        "created_at": "2026-01-01T00:00:00Z"}],
            "default_columns": [],
            "columns": [],
            "agents": [
                {"id": "a-alice", "name": "alice", "definition": "alice",
                 "mailbox_status": "active", "workspace": "ws1", "status": "offline",
                 "registered_at": "2026-01-01T00:00:00Z", "last_seen_at": "2026-01-01T00:00:00Z"},
                {"id": "a-bob", "name": "bob", "definition": "bob",
                 "mailbox_status": "active", "workspace": "ws1", "status": "offline",
                 "registered_at": "2026-01-01T00:00:00Z", "last_seen_at": "2026-01-01T00:00:00Z"}
            ],
            "tasks": [],
            "messages": [],
            "chats": [{
                "id": "ch-1", "workspace": "ws1", "title": "Design review",
                "participants": ["a-alice", "a-bob"], "status": "open",
                "created_at": "2026-01-01T00:00:00Z"
            }],
            "chat_messages": [
                {"id": "cm-1", "chat": "ch-1", "from": "user", "body": "thoughts?",
                 "sent_at": "2026-01-01T00:00:00Z"},
                {"id": "cm-2", "chat": "ch-1", "from": "a-alice", "body": "looks good",
                 "sent_at": "2026-01-01T00:00:01Z"}
            ],
        }))
        .unwrap(),
    )
    .unwrap();

    let s = Store::load_or_init(&path).unwrap();
    assert_eq!(s.seq(), 3, "state kept, not reset");
    assert!(!path.with_extension("json.bak").exists());

    let chat = s.chat("ch-1").unwrap();
    assert_eq!(chat.participants, vec!["alice", "bob"]);
    assert_eq!(s.chat_messages("ch-1")[1].from, "alice");
    // History already went out as mail under the old model, so every cursor
    // starts at the newest message rather than replaying the backlog.
    assert!(s.chat_pending("ws1", "alice", None).is_empty());
    assert!(s.chat_pending("ws1", "bob", None).is_empty());
}

#[test]
fn task_owned_registration_claims_and_conditionally_releases() {
    let (_tmp, mut s) = store_ws1();
    let task = s
        .create_task("ws1", "owned", String::new(), None, None)
        .unwrap();
    let agent = s
        .register_agent_for_task(RegisterAgentForTaskParams {
            id: None,
            name: Some("worker-t-1"),
            workspace: "ws1".into(),
            harness: Some("claude".into()),
            cwd: Some("/tmp".into()),
            run_pid: Some(42),
            run_socket: Some("/tmp/42.sock".into()),
            task_id: &task.id,
            definition: Some("worker".into()),
            incumbent_route_live: false,
        })
        .unwrap();
    assert_eq!(
        s.task(&task.id).unwrap().assignee.as_deref(),
        Some(agent.id.as_str())
    );
    assert_eq!(agent.definition.as_deref(), Some("worker"));
    // Re-registration by id is idempotent while the ticket is still owned.
    s.register_agent_for_task(RegisterAgentForTaskParams {
        id: Some(&agent.id),
        name: None,
        workspace: "ws1".into(),
        harness: None,
        cwd: None,
        run_pid: Some(42),
        run_socket: None,
        task_id: &task.id,
        definition: Some("worker".into()),
        incumbent_route_live: false,
    })
    .unwrap();
    assert!(!s.release_task(&task.id, "a-someone-else").unwrap());
    assert!(s.release_task(&task.id, &agent.id).unwrap());
    assert_eq!(s.task(&task.id).unwrap().assignee, None);
}

/// The instance→ticket link must outlive the assignee slot: that slot is
/// cleared on release and reclaimed by the next agent to pick the ticket up,
/// so it cannot answer "which running process was spawned for this ticket?".
#[test]
fn task_owned_registration_records_an_immutable_ticket() {
    let (_tmp, mut s) = store_ws1();
    let one = s
        .create_task("ws1", "first", String::new(), None, None)
        .unwrap();
    let two = s
        .create_task("ws1", "second", String::new(), None, None)
        .unwrap();
    let three = s
        .create_task("ws1", "third", String::new(), None, None)
        .unwrap();
    let params = |name, task_id| RegisterAgentForTaskParams {
        id: None,
        name: Some(name),
        workspace: "ws1".into(),
        harness: Some("claude".into()),
        cwd: Some("/tmp".into()),
        run_pid: Some(42),
        run_socket: Some("/tmp/42.sock".into()),
        task_id,
        definition: Some("worker".into()),
        incumbent_route_live: false,
    };
    let worker = s
        .register_agent_for_task(params("worker-t-1", &one.id))
        .unwrap();
    assert_eq!(worker.task.as_deref(), Some(one.id.as_str()));

    // Assignee churn: the first instance releases the ticket and a second one
    // claims it. The released instance still names the ticket it works on.
    assert!(s.release_task(&one.id, &worker.id).unwrap());
    let reviewer = s
        .register_agent_for_task(params("reviewer-t-1", &one.id))
        .unwrap();
    assert_eq!(
        s.task(&one.id).unwrap().assignee.as_deref(),
        Some(reviewer.id.as_str())
    );
    assert_eq!(
        s.agent(&worker.id).unwrap().task.as_deref(),
        Some(one.id.as_str())
    );

    // Write-once: a re-announcing instance keeps its original ticket even if
    // the registration names another.
    s.register_agent_for_task(RegisterAgentForTaskParams {
        id: Some(&worker.id),
        name: None,
        workspace: "ws1".into(),
        harness: None,
        cwd: None,
        run_pid: Some(42),
        run_socket: None,
        task_id: &two.id,
        definition: Some("worker".into()),
        incumbent_route_live: false,
    })
    .unwrap();
    assert_eq!(
        s.agent(&worker.id).unwrap().task.as_deref(),
        Some(one.id.as_str())
    );

    // A workspace definition's long-lived mailbox outlives every ticket and
    // must never be tied to one — whoever consumes `task` stops processes.
    let mailboxes = s
        .reconcile_definition_mailboxes("ws1", &["meta".to_string()])
        .unwrap();
    let meta = mailboxes.iter().find(|a| a.name == "meta").unwrap().clone();
    s.register_agent_for_task(RegisterAgentForTaskParams {
        id: Some(&meta.id),
        name: None,
        workspace: "ws1".into(),
        harness: None,
        cwd: None,
        run_pid: Some(7),
        run_socket: None,
        task_id: &three.id,
        definition: Some("meta".into()),
        incumbent_route_live: false,
    })
    .unwrap();
    assert_eq!(s.agent(&meta.id).unwrap().task, None);
}

#[test]
fn v3_state_migrates_in_place() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 3,
            "seq": 11,
            "boards": [{"id": "ws1", "workspace": "ws1", "name": "Main", "created_at": "2026-01-01T00:00:00Z"}],
            "default_columns": [{"name": "Todo", "status": "todo"}, {"name": "Done", "status": "done"}],
            "columns": [
                {"id": "c-1", "board": "ws1", "name": "Todo", "order": 0, "status": "todo"},
                {"id": "c-2", "board": "ws1", "name": "Done", "order": 1, "status": "done"},
            ],
            "agents": [],
            "tasks": [],
            "messages": [],
        }))
        .unwrap(),
    )
    .unwrap();
    let s = Store::load_or_init(&path).unwrap();
    assert_eq!(s.seq(), 11, "state kept, not reset");
    assert!(!path.with_extension("json.bak").exists());
    // Stale status keys drop; column order decides done-ness.
    let cols = s.columns("ws1");
    assert_eq!(cols.len(), 2);
    assert_eq!(s.done_column("ws1").unwrap().id, "c-2");
    assert_eq!(cols[0].transitions, None);
}

#[test]
fn load_clears_queued_at_on_blocked_cards() {
    // Older states could hold blocked+queued cards (blocking didn't
    // clear the queue position); blocked now supersedes queued.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("state.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 4,
            "seq": 3,
            "boards": [{"id": "ws1", "workspace": "ws1", "name": "Main", "created_at": "2026-01-01T00:00:00Z"}],
            "default_columns": [{"name": "Todo"}],
            "columns": [{"id": "c-1", "board": "ws1", "name": "Todo", "order": 0}],
            "agents": [],
            "tasks": [{
                "id": "t-a1b2c3d4e5f6",
                "board": "ws1",
                "title": "stuck",
                "description": "",
                "column": "c-1",
                "tags": [],
                "worklog": [],
                "blocked": {"reason": "old", "by": "user", "at": "2026-01-01T00:00:00Z"},
                "queued_at": "2026-01-01T00:00:00Z",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z"
            }],
            "messages": [],
        }))
        .unwrap(),
    )
    .unwrap();
    let s = Store::load_or_init(&path).unwrap();
    let t = s.task("t-a1b2c3d4e5f6").unwrap();
    assert!(t.blocked.is_some());
    assert_eq!(t.queued_at, None);
}

#[test]
fn block_and_unblock_flow() {
    let (_tmp, mut s) = store_ws1();
    let agent = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    let t = s
        .create_task("ws1", "stuck", String::new(), None, None)
        .unwrap();
    s.commit().unwrap();
    assert!(s.block_task(&t.id, "  ", &agent.id).is_err());
    let blocked = s.block_task(&t.id, "needs prod creds", &agent.id).unwrap();
    let info = blocked.blocked.as_ref().unwrap();
    assert_eq!(info.reason, "needs prod creds");
    assert_eq!(info.by, agent.id);
    assert!(
        blocked
            .worklog
            .iter()
            .any(|w| w.text == "blocked: needs prod creds")
    );
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.blocked"));
    // Unblock clears it; idempotent afterwards.
    let un = s.unblock_task(&t.id, ACTOR_USER).unwrap();
    assert!(un.blocked.is_none());
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.unblocked"));
    s.unblock_task(&t.id, ACTOR_USER).unwrap();
    // With unanswered questions, manual unblock is refused.
    s.add_question(
        &t.id,
        &agent.id,
        "Which env?",
        QuestionKind::SingleSelect,
        vec!["dev".into(), "prod".into()],
    )
    .unwrap();
    assert!(matches!(
        s.unblock_task(&t.id, ACTOR_USER).unwrap_err(),
        StoreError::Conflict(_)
    ));
}

#[test]
fn questions_auto_block_and_answer_sends_mail() {
    let (_tmp, mut s) = store_ws1();
    let agent = s
        .register_agent(RegisterAgentParams {
            name: Some("dev"),
            workspace: Some("ws1".into()),
            ..Default::default()
        })
        .unwrap();
    let t = s
        .create_task("ws1", "ambiguous", String::new(), None, None)
        .unwrap();
    s.assign_task(&t.id, &agent.id).unwrap();
    s.commit().unwrap();
    // Validation: select kinds need options, others refuse them.
    assert!(
        s.add_question(&t.id, &agent.id, "Pick", QuestionKind::SingleSelect, vec![])
            .is_err()
    );
    assert!(
        s.add_question(
            &t.id,
            &agent.id,
            "Sure?",
            QuestionKind::Boolean,
            vec!["yes".into(), "no".into()]
        )
        .is_err()
    );
    // Asking auto-blocks.
    let task = s
        .add_question(
            &t.id,
            &agent.id,
            "Which db?",
            QuestionKind::SingleSelect,
            vec!["sqlite".into(), "postgres".into()],
        )
        .unwrap();
    assert!(task.blocked.is_some());
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.question.added"));
    assert!(events.iter().any(|e| e.kind == "task.blocked"));
    let q1 = task.questions[0].id.clone();
    let task = s
        .add_question(
            &t.id,
            &agent.id,
            "Anything else?",
            QuestionKind::Freetext,
            vec![],
        )
        .unwrap();
    let q2 = task.questions[1].id.clone();
    s.commit().unwrap();
    // Answer validation.
    let bad = |question: &str, selected: Vec<&str>, text: Option<&str>| AnswerInput {
        question: question.into(),
        selected: selected.into_iter().map(String::from).collect(),
        text: text.map(String::from),
        follow_up: None,
    };
    assert!(
        s.answer_questions(&t.id, vec![bad(&q1, vec!["mysql"], None)], ACTOR_USER)
            .is_err(),
        "unknown option"
    );
    assert!(
        s.answer_questions(&t.id, vec![bad(&q2, vec![], None)], ACTOR_USER)
            .is_err(),
        "freetext needs text"
    );
    // Answering one keeps the card blocked.
    let task = s
        .answer_questions(
            &t.id,
            vec![AnswerInput {
                question: q1.clone(),
                selected: vec!["sqlite".into()],
                text: Some("prefer WAL mode".into()),
                follow_up: Some("Should reads go through a cache?".into()),
            }],
            ACTOR_USER,
        )
        .unwrap();
    assert!(task.blocked.is_some());
    assert!(s.list_mail(&agent.id, true).is_empty(), "no mail yet");
    // Re-answering is refused.
    assert!(matches!(
        s.answer_questions(&t.id, vec![bad(&q1, vec!["sqlite"], None)], ACTOR_USER)
            .unwrap_err(),
        StoreError::Conflict(_)
    ));
    s.commit().unwrap();
    // Answering the last one unblocks and mails the assignee the Q&A.
    let task = s
        .answer_questions(
            &t.id,
            vec![AnswerInput {
                question: q2.clone(),
                selected: vec![],
                text: Some("No, ship it".into()),
                follow_up: None,
            }],
            ACTOR_USER,
        )
        .unwrap();
    assert!(task.blocked.is_none());
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.unblocked"));
    assert!(events.iter().any(|e| e.kind == "message.sent"));
    let mail = s.list_mail(&agent.id, true);
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].from, ACTOR_SYSTEM);
    assert_eq!(mail[0].task.as_deref(), Some(t.id.as_str()));
    assert!(mail[0].body.contains("Which db?"));
    assert!(mail[0].body.contains("sqlite"));
    assert!(mail[0].body.contains("prefer WAL mode"));
    assert!(mail[0].body.contains("Should reads go through a cache?"));
    // Unassigned tasks answer fine without mail.
    let t2 = s
        .create_task("ws1", "solo", String::new(), None, None)
        .unwrap();
    let task = s
        .add_question(&t2.id, &agent.id, "Really?", QuestionKind::Boolean, vec![])
        .unwrap();
    let q = task.questions[0].id.clone();
    let answered = s
        .answer_questions(
            &t2.id,
            vec![AnswerInput {
                question: q,
                selected: vec!["yes".into()],
                text: None,
                follow_up: None,
            }],
            ACTOR_USER,
        )
        .unwrap();
    assert!(answered.blocked.is_none());
    assert_eq!(s.list_mail(&agent.id, true).len(), 1, "no extra mail");
}

/* ----- archive ----------------------------------------------------------- */

/// A Done-column task on ws1 (created straight into Done — no transition
/// hop needed for a fixture).
fn done_task(s: &mut Store, title: &str, parent: Option<String>) -> Task {
    s.create_task("ws1", title, String::new(), parent, Some("Done"))
        .unwrap()
}

fn done_id(s: &Store) -> String {
    s.done_column("ws1").unwrap().id.clone()
}

#[test]
fn archive_column_files_settled_cards_and_reports_the_rest() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let settled = done_task(&mut s, "settled", None);
    let assigned = done_task(&mut s, "assigned", None);
    let blocked = done_task(&mut s, "blocked", None);
    let asked = done_task(&mut s, "asked", None);
    let running = done_task(&mut s, "running", None);
    s.register_agent(RegisterAgentParams {
        id: None,
        name: Some("dev"),
        workspace: Some("ws1".into()),
        harness: None,
        cwd: None,
        run_pid: None,
        run_socket: None,
        incumbent_route_live: false,
    })
    .unwrap();
    s.assign_task(&assigned.id, "dev").unwrap();
    s.block_task(&blocked.id, "needs a human", ACTOR_USER)
        .unwrap();
    s.add_question(
        &asked.id,
        ACTOR_USER,
        "ship it?",
        QuestionKind::Boolean,
        vec![],
    )
    .unwrap();
    // An instance registered *for* the card: it claims the ticket, then the
    // assignee is released while the session is still online. Only the
    // Agent.task check catches this one.
    s.register_agent_for_task(RegisterAgentForTaskParams {
        id: None,
        name: Some("worker-run"),
        workspace: "ws1".into(),
        harness: Some("claude".into()),
        cwd: None,
        run_pid: Some(4242),
        run_socket: Some("/run/live.sock".into()),
        task_id: &running.id,
        definition: Some("worker".into()),
        incumbent_route_live: false,
    })
    .unwrap();
    s.unassign_task(&running.id).unwrap();
    assert!(s.task(&running.id).unwrap().assignee.is_none());
    s.commit().unwrap();

    let outcome = s.archive_column(&done).unwrap();
    assert_eq!(outcome.archived, vec![settled.id.clone()]);
    let mut skipped: Vec<(String, String)> = outcome
        .skipped
        .iter()
        .map(|sk| (sk.task.clone(), sk.reason.clone()))
        .collect();
    skipped.sort();
    let mut want = vec![
        (assigned.id.clone(), "assigned".to_string()),
        (blocked.id.clone(), "blocked".to_string()),
        (asked.id.clone(), "blocked".to_string()),
        (running.id.clone(), "agent running".to_string()),
    ];
    want.sort();
    assert_eq!(skipped, want, "{:?}", outcome.skipped);
    assert!(s.task(&settled.id).unwrap().archived_at.is_some());
    assert!(s.task(&assigned.id).unwrap().archived_at.is_none());

    // One event for the batch, carrying the board so the web UI can scope its
    // refetch.
    let events = s.commit().unwrap();
    let archived = events.iter().find(|e| e.kind == "task.archived").unwrap();
    assert_eq!(archived.payload["board"], "ws1");
    assert_eq!(archived.payload["column"], done);
    assert_eq!(archived.payload["count"], 1);
    assert_eq!(archived.payload["skipped"], 4);
    assert_eq!(
        events.iter().filter(|e| e.kind == "task.archived").count(),
        1
    );

    // Re-archiving is a no-op, not a pile of "already archived" skips.
    let again = s.archive_column(&done).unwrap();
    assert!(again.archived.is_empty());
    assert_eq!(again.skipped.len(), 4);
    assert!(s.commit().unwrap().is_empty(), "no event for a no-op");
}

#[test]
fn open_questions_alone_skip_a_card() {
    // Belt and braces: `add_question` auto-blocks, so the question check only
    // shows up on a card that was already blocked for another reason. Force
    // the state the check exists for.
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let t = done_task(&mut s, "asked", None);
    s.add_question(&t.id, ACTOR_USER, "ship it?", QuestionKind::Boolean, vec![])
        .unwrap();
    s.state
        .tasks
        .iter_mut()
        .find(|task| task.id == t.id)
        .unwrap()
        .blocked = None;
    let outcome = s.archive_column(&done).unwrap();
    assert!(outcome.archived.is_empty());
    assert_eq!(outcome.skipped[0].reason, "open questions");
}

#[test]
fn archive_is_subtree_atomic() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let parent = done_task(&mut s, "parent", None);
    let kid_a = done_task(&mut s, "kid a", Some(parent.id.clone()));
    let kid_b = done_task(&mut s, "kid b", Some(parent.id.clone()));
    let grandkid = done_task(&mut s, "grandkid", Some(kid_a.id.clone()));
    s.commit().unwrap();

    let outcome = s.archive_column(&done).unwrap();
    // The root is what is reported; the whole subtree goes with it.
    assert_eq!(outcome.archived, vec![parent.id.clone()]);
    assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
    let stamps: Vec<String> = [&parent.id, &kid_a.id, &kid_b.id, &grandkid.id]
        .iter()
        .map(|id| s.task(id).unwrap().archived_at.clone().unwrap())
        .collect();
    assert_eq!(
        stamps
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        1
    );
    let events = s.commit().unwrap();
    let archived = events.iter().find(|e| e.kind == "task.archived").unwrap();
    assert_eq!(archived.payload["count"], 4, "every member is in the batch");
}

#[test]
fn a_subtree_reaching_out_of_the_column_archives_nothing() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let parent = done_task(&mut s, "parent", None);
    let kid = s
        .create_task(
            "ws1",
            "still working",
            String::new(),
            Some(parent.id.clone()),
            Some("In Progress"),
        )
        .unwrap();
    s.commit().unwrap();

    let outcome = s.archive_column(&done).unwrap();
    assert!(outcome.archived.is_empty());
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(outcome.skipped[0].task, parent.id);
    assert_eq!(
        outcome.skipped[0].reason,
        format!("subtask {} not settled", kid.id)
    );
    assert!(s.task(&parent.id).unwrap().archived_at.is_none());
    assert!(s.task(&kid.id).unwrap().archived_at.is_none());
}

#[test]
fn a_done_subtask_of_a_live_parent_is_never_archived_alone() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let parent = s
        .create_task("ws1", "parent", String::new(), None, Some("In Progress"))
        .unwrap();
    let kid = done_task(&mut s, "kid", Some(parent.id.clone()));
    s.commit().unwrap();

    let outcome = s.archive_column(&done).unwrap();
    assert!(outcome.archived.is_empty());
    assert_eq!(outcome.skipped.len(), 1);
    assert_eq!(outcome.skipped[0].task, kid.id);
    assert_eq!(outcome.skipped[0].reason, "subtask of a live card");
    // Invariant: a live parent never has an archived child, so its
    // `done/total subtasks` counter is unchanged.
    assert!(s.task(&kid.id).unwrap().archived_at.is_none());
    assert!(s.task(&parent.id).unwrap().archived_at.is_none());
}

#[test]
fn archive_column_rejects_an_unknown_column_and_shrugs_at_an_empty_one() {
    let (_tmp, mut s) = store_ws1();
    assert!(matches!(
        s.archive_column("c-nope").unwrap_err(),
        StoreError::NotFound(_)
    ));
    let outcome = s.archive_column(&done_id(&s)).unwrap();
    assert!(outcome.archived.is_empty() && outcome.skipped.is_empty());
}

#[test]
fn archived_cards_leave_the_board_snapshot_but_stay_readable() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let t = done_task(&mut s, "filed", None);
    let live = s
        .create_task("ws1", "still here", String::new(), None, None)
        .unwrap();
    s.archive_column(&done).unwrap();
    s.commit().unwrap();

    let board = s.board("ws1").unwrap();
    let ids: Vec<&str> = board["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![live.id.as_str()]);
    // Id lookups, worklog and updates keep working on an archived card.
    assert!(s.task(&t.id).is_some());
    s.worklog_append(&t.id, ACTOR_USER, "still filing notes")
        .unwrap();
    s.update_task(&t.id, Some("renamed".into()), None, None, None)
        .unwrap();
    assert_eq!(s.task(&t.id).unwrap().title, "renamed");
}

#[test]
fn archived_cards_refuse_board_state_changes() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let t = done_task(&mut s, "filed", None);
    s.register_agent(RegisterAgentParams {
        id: None,
        name: Some("dev"),
        workspace: Some("ws1".into()),
        harness: None,
        cwd: None,
        run_pid: None,
        run_socket: None,
        incumbent_route_live: false,
    })
    .unwrap();
    s.archive_column(&done).unwrap();
    s.commit().unwrap();

    let review = s.resolve_column("ws1", "Review").unwrap().id.clone();
    for err in [
        s.move_task(&t.id, &review).unwrap_err(),
        // Same-column move: the guard must beat the "already there" early
        // return, or `task.done` would report success on an archived card.
        s.complete_task(&t.id).unwrap_err(),
        s.assign_task(&t.id, "dev").unwrap_err(),
        s.block_task(&t.id, "why not", ACTOR_USER).unwrap_err(),
        s.unblock_task(&t.id, ACTOR_USER).unwrap_err(),
        s.add_question(&t.id, ACTOR_USER, "eh?", QuestionKind::Boolean, vec![])
            .unwrap_err(),
        s.reassign_task(&t.id, "ws2", ACTOR_USER).unwrap_err(),
    ] {
        assert!(
            matches!(&err, StoreError::Conflict(m) if m.contains("is archived")),
            "{err:?}"
        );
    }
    assert_eq!(s.task(&t.id).unwrap().column, done);
}

#[test]
fn unarchive_restores_the_subtree_and_refuses_a_child_alone() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    let parent = done_task(&mut s, "parent", None);
    let kid = done_task(&mut s, "kid", Some(parent.id.clone()));
    s.archive_column(&done).unwrap();
    s.commit().unwrap();

    // A child of an archived parent points at the parent instead of orphaning
    // itself back onto the board.
    let err = s.unarchive_task(&kid.id).unwrap_err();
    assert!(
        matches!(&err, StoreError::Conflict(m) if m.contains(&parent.id)),
        "{err:?}"
    );

    let restored = s.unarchive_task(&parent.id).unwrap();
    assert_eq!(restored.len(), 2);
    assert!(s.task(&parent.id).unwrap().archived_at.is_none());
    assert!(s.task(&kid.id).unwrap().archived_at.is_none());
    // Back in the column it was archived from, and back on the board.
    assert_eq!(s.task(&parent.id).unwrap().column, done);
    assert_eq!(
        s.board("ws1").unwrap()["tasks"].as_array().unwrap().len(),
        2
    );
    let events = s.commit().unwrap();
    let ev = events.iter().find(|e| e.kind == "task.unarchived").unwrap();
    assert_eq!(ev.payload["task"]["board"], "ws1");
    assert_eq!(ev.payload["task_ids"].as_array().unwrap().len(), 2);

    // Idempotent: not archived is a no-op, not an error.
    assert!(s.unarchive_task(&parent.id).unwrap().is_empty());
    assert!(s.commit().unwrap().is_empty());
    assert!(matches!(
        s.unarchive_task("t-nope").unwrap_err(),
        StoreError::NotFound(_)
    ));
}

#[test]
fn archiving_frees_the_wip_slot_it_held() {
    let (_tmp, mut s) = store_ws1();
    let done = done_id(&s);
    s.update_column(
        &done,
        UpdateColumnParams {
            max_tasks: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    let first = done_task(&mut s, "first", None);
    let queued = done_task(&mut s, "queued", None);
    assert!(queued.queued_at.is_some(), "the limit is doing its job");
    s.commit().unwrap();

    // The queued card is not settled, so it stays; archiving the active one
    // frees its slot and the queue drains.
    let outcome = s.archive_column(&done).unwrap();
    assert_eq!(outcome.archived, vec![first.id.clone()]);
    assert_eq!(outcome.skipped[0].reason, "queued");
    assert!(
        s.task(&queued.id).unwrap().queued_at.is_none(),
        "an archived card must not keep holding the slot"
    );
    let events = s.commit().unwrap();
    assert!(events.iter().any(|e| e.kind == "task.dequeued"));
}
