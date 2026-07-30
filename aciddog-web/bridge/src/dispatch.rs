//! Column automation: what one aciddog-task daemon event asks the bridge to
//! do, and the doing of it.
//!
//! Before #21 that decision was spread over three files. `taskman` parsed the
//! event line — *twice*, once for the column's agent/script binding and once
//! for the done-column reap, so a single `task.moved` could put two messages
//! on one channel. `main` then matched the message and picked the function,
//! and `taskman` ran it. The entrypoint's hop carried no logic of its own
//! beyond a drain check, yet every routing question had to pass through it.
//!
//! Now one event yields at most one [`DispatchRequest`] — the card, the
//! automation bound to the column it entered, and whether that entry could
//! also be a completion — and [`execute`] is the single place that decides
//! what becomes of it. `main` owns the channel and the worker task and knows
//! nothing else.
//!
//! The request is still serialisable, and deliberately so: a container-swap
//! drain parks pending dispatches on disk for the next bridge to replay
//! (`selfupdate::defer_dispatch`), and the daemon emits each entry event
//! exactly once, so anything dropped inside the swap window is dropped for
//! good. What #21 removed is persistence *shaping the routing* — the drain
//! check now sits beside the routing it guards, and the shape below models one
//! event honestly instead of carrying one variant per handler function.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::routes::AppState;

/// One daemon entry event, reduced to the work it asks for.
///
/// Both facets are optional and independent, because the two questions a card
/// entering a column raises are independent: *does this column bind an agent
/// or a script?* and *did the card just land in its board's done column?* A
/// move into a script-bound column answers yes to both — that pair is the case
/// the old two-parser split expressed as two channel messages.
///
/// `#[serde(from)]` below is what keeps a drain parked by an older bridge
/// replayable; see [`Wire`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Wire")]
pub struct DispatchRequest {
    /// The card that entered a column.
    pub task: String,
    /// Automation bound to the column it entered.
    pub automation: Option<Automation>,
    /// Set when the entry was a *move*, and so a candidate completion.
    pub completion: Option<Completion>,
}

/// The mutually exclusive column bindings the daemon stamps on an entry event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Automation {
    /// Launch and assign this workspace agent definition onto the card.
    Agent { definition: String },
    /// Run this workspace script definition for the card. `column` is where
    /// the card must still be for the run to count as successful.
    Script { script: String, column: String },
}

/// Where a moved card landed. Whether that column is actually the board's done
/// column needs the board's column list, which the event does not carry — so
/// the check happens in `taskman::reap_ticket_agents`, and this is only the
/// coordinates it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Completion {
    pub board: String,
    pub column: String,
}

/// What one request resolved to.
///
/// This exists so the routing is assertable: every arm is reachable from a
/// plain [`DispatchRequest`] plus a drain flag, with no daemon, no workspace
/// and no `AppState` — which is what this path had none of before #21.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A container swap was draining, so the request went to disk instead of
    /// running. Nothing else happened; the next bridge replays it.
    Deferred,
    /// Ran, taking these steps in this order. Empty is unreachable from
    /// [`from_event`] (a request asking for nothing is never emitted) but is
    /// expressible, so a hand-built or replayed request degrades to a no-op
    /// rather than to a panic.
    Ran(Vec<Step>),
}

/// One unit of work `execute` performs, in the order it performs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `taskman::auto_dispatch` — assign the column's agent onto the card.
    Agent,
    /// `taskman::start_script_dispatch` — run the column's script.
    Script,
    /// `taskman::reap_ticket_agents` — resolve the board's done column and,
    /// if this is it, stop the instances spawned for the ticket.
    Reap,
}

/// Read the work out of a daemon `event` notification, already parsed. Taking
/// the `Value` rather than the line is the other half of #21's "parse once":
/// the subscriber deserialises each line a single time and hands the same
/// value to the bus payload and to this.
///
/// `None` means the event asks for no work at all — including for every value
/// that is not an entry event, since those carry no `/params/kind`.
pub fn from_event(event: &Value) -> Option<DispatchRequest> {
    let kind = event.pointer("/params/kind").and_then(Value::as_str)?;
    let payload = event.pointer("/params/payload")?;
    let task = payload.pointer("/task/id").and_then(Value::as_str)?;
    let automation = automation(kind, payload);
    let completion = completion(kind, payload);
    // No binding and not a move: nothing goes on the channel. Most daemon
    // events are this, so the check is what keeps the worker quiet.
    (automation.is_some() || completion.is_some()).then(|| DispatchRequest {
        task: task.to_string(),
        automation,
        completion,
    })
}

/// A task actively entering an automation-bound column wants its agent or
/// script launched. Queued entries carry no binding until they dequeue; an
/// unblock is a fresh column entry (the daemon stamps the binding only when
/// the card comes out active and unassigned).
fn automation(kind: &str, payload: &Value) -> Option<Automation> {
    if !matches!(
        kind,
        "task.moved" | "task.created" | "task.dequeued" | "task.unblocked"
    ) {
        return None;
    }
    if !payload.pointer("/task/assignee")?.is_null() {
        return None;
    }
    if payload
        .pointer("/task/blocked")
        .is_some_and(|blocked| !blocked.is_null())
    {
        return None;
    }
    if let Some(definition) = payload.get("column_agent").and_then(Value::as_str) {
        return Some(Automation::Agent {
            definition: definition.to_string(),
        });
    }
    let script = payload.get("column_script").and_then(Value::as_str)?;
    let column = payload.pointer("/task/column").and_then(Value::as_str)?;
    Some(Automation::Script {
        script: script.to_string(),
        column: column.to_string(),
    })
}

/// A card changing column may have just completed. Only a move counts — a
/// create or an unblock is not a completion — and, unlike the automation
/// above, an assigned card still counts: the agent that finished the work
/// usually still owns the card.
///
/// A column that binds an *agent* is skipped, because the `Agent` automation
/// this same event carries is about to spawn an instance for this very ticket
/// and the reap would kill it the moment it registered.
fn completion(kind: &str, payload: &Value) -> Option<Completion> {
    if kind != "task.moved" {
        return None;
    }
    if payload
        .get("column_agent")
        .and_then(Value::as_str)
        .is_some()
    {
        return None;
    }
    Some(Completion {
        board: payload
            .pointer("/task/board")
            .and_then(Value::as_str)?
            .to_string(),
        column: payload
            .pointer("/task/column")
            .and_then(Value::as_str)?
            .to_string(),
    })
}

/// The steps a request resolves to, before any of them run — the whole routing
/// decision, as a pure function of the request and the drain flag. `execute`
/// below performs exactly this list, in this order; none of the three calls it
/// makes can fail in a way that changes the answer (each logs and returns), so
/// the plan *is* the outcome.
fn resolve(request: &DispatchRequest, draining: bool) -> Outcome {
    // A container swap drains ticket pickup first. Park what arrives in that
    // window rather than starting an agent this process is about to be
    // replaced out from under.
    if draining {
        return Outcome::Deferred;
    }
    let mut steps = Vec::new();
    match request.automation {
        Some(Automation::Agent { .. }) => steps.push(Step::Agent),
        Some(Automation::Script { .. }) => steps.push(Step::Script),
        None => {}
    }
    if request.completion.is_some() {
        steps.push(Step::Reap);
    }
    Outcome::Ran(steps)
}

/// Do what one request asks. The worker task in `main` calls only this.
///
/// Agent dispatch and the reap are awaited in place, so they stay serialized
/// against later entries: the reap must not race a spawn for the same ticket,
/// and a stop is bounded by aciddog-run's SIGTERM grace. `start_script_dispatch`
/// spawns and returns, so a long compile never stalls the next entry.
pub async fn execute(state: &AppState, request: DispatchRequest) -> Outcome {
    let outcome = resolve(&request, state.updates.is_draining());
    if matches!(outcome, Outcome::Deferred) {
        crate::selfupdate::defer_dispatch(state, &request);
        return outcome;
    }
    let DispatchRequest {
        task,
        automation,
        completion,
    } = request;
    match automation {
        Some(Automation::Agent { definition }) => {
            crate::taskman::auto_dispatch(state, &task, &definition).await;
        }
        Some(Automation::Script { script, column }) => {
            crate::taskman::start_script_dispatch(state, task.clone(), script, column).await;
        }
        None => {}
    }
    if let Some(Completion { board, column }) = completion {
        crate::taskman::reap_ticket_agents(state, &task, &board, &column).await;
    }
    outcome
}

/* ------------------------------ on-disk shape ---------------------------- */

/// What a parked dispatch may look like on disk.
///
/// `Current` is what [`DispatchRequest`] serialises to. `Legacy` is the
/// one-variant-per-handler enum #21 replaced, and is read for exactly the
/// window that matters: the drain that parks a dispatch is the *previous*
/// bridge's, and the bridge that replays it is the one carrying this change.
/// Without this arm, the update that ships #21 would silently drop every
/// dispatch parked by the swap performing it — which is the one thing
/// `defer_dispatch` exists to prevent.
#[derive(Deserialize)]
#[serde(untagged)]
enum Wire {
    Current {
        task: String,
        #[serde(default)]
        automation: Option<Automation>,
        #[serde(default)]
        completion: Option<Completion>,
    },
    Legacy(Legacy),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Legacy {
    Agent {
        task: String,
        definition: String,
    },
    Script {
        task: String,
        script: String,
        column: String,
    },
    Done {
        task: String,
        board: String,
        column: String,
    },
}

impl From<Wire> for DispatchRequest {
    fn from(wire: Wire) -> Self {
        match wire {
            Wire::Current {
                task,
                automation,
                completion,
            } => Self {
                task,
                automation,
                completion,
            },
            // The legacy variants were one message each, so each maps onto a
            // request with a single facet set — including the script/done pair
            // the old parser emitted as two separate messages, which replays as
            // two single-facet requests and performs the same two steps.
            Wire::Legacy(Legacy::Agent { task, definition }) => Self {
                task,
                automation: Some(Automation::Agent { definition }),
                completion: None,
            },
            Wire::Legacy(Legacy::Script {
                task,
                script,
                column,
            }) => Self {
                task,
                automation: Some(Automation::Script { script, column }),
                completion: None,
            },
            Wire::Legacy(Legacy::Done {
                task,
                board,
                column,
            }) => Self {
                task,
                automation: None,
                completion: Some(Completion { board, column }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A daemon notification line, parsed the way the subscriber parses it.
    fn event(kind: &str, payload: Value) -> Value {
        json!({"jsonrpc": "2.0", "method": "event", "params": {"seq": 1, "kind": kind, "payload": payload}})
    }

    /// The payload the daemon stamps on an entry event.
    fn payload(agent: Value, script: Value, assignee: Value, blocked: Value) -> Value {
        json!({
            "task": {"id": "t-1", "board": "b-1", "column": "c-1", "assignee": assignee, "blocked": blocked},
            "column_agent": agent,
            "column_script": script,
            "workspace": "ws1",
        })
    }

    fn agent_binding(definition: &str) -> Option<Automation> {
        Some(Automation::Agent {
            definition: definition.into(),
        })
    }

    fn script_binding(script: &str, column: &str) -> Option<Automation> {
        Some(Automation::Script {
            script: script.into(),
            column: column.into(),
        })
    }

    fn landed(board: &str, column: &str) -> Option<Completion> {
        Some(Completion {
            board: board.into(),
            column: column.into(),
        })
    }

    #[test]
    fn entry_into_a_bound_column_dispatches_only_while_unassigned_and_unblocked() {
        let bound = |kind: &str, agent: Value, script: Value| {
            from_event(&event(
                kind,
                payload(agent, script, Value::Null, Value::Null),
            ))
            .and_then(|r| r.automation)
        };
        assert_eq!(
            bound("task.moved", json!("worker"), Value::Null),
            agent_binding("worker")
        );
        assert_eq!(
            bound("task.created", Value::Null, json!("lint")),
            script_binding("lint", "c-1")
        );
        // A dequeued card entering a free WIP slot dispatches like a move, and
        // an unblock into a free slot is a fresh entry.
        assert_eq!(
            bound("task.dequeued", json!("worker"), Value::Null),
            agent_binding("worker")
        );
        assert_eq!(
            bound("task.unblocked", json!("worker"), Value::Null),
            agent_binding("worker")
        );
        assert_eq!(bound("task.unblocked", Value::Null, Value::Null), None);
        // No binding, already assigned, still blocked, or an unrelated kind.
        assert_eq!(bound("task.moved", Value::Null, Value::Null), None);
        assert_eq!(bound("task.updated", json!("worker"), Value::Null), None);
        assert_eq!(
            from_event(&event(
                "task.unblocked",
                payload(json!("worker"), Value::Null, json!("a-1"), Value::Null),
            )),
            None,
            "an assigned card carries no automation, and an unblock is no completion"
        );
        assert_eq!(
            from_event(&event(
                "task.moved",
                payload(
                    Value::Null,
                    json!("lint"),
                    Value::Null,
                    json!({"reason": "stop"})
                ),
            ))
            .and_then(|r| r.automation),
            None,
            "a blocked card is not entering the column"
        );
    }

    #[test]
    fn every_move_is_a_completion_candidate_except_into_an_agent_column() {
        let moved = |agent: Value, assignee: Value| {
            from_event(&event(
                "task.moved",
                payload(agent, Value::Null, assignee, Value::Null),
            ))
            .and_then(|r| r.completion)
        };
        // Whether c-1 is actually the done column is the reap's call — the
        // event carries no column list, so every move is a candidate.
        assert_eq!(moved(Value::Null, Value::Null), landed("b-1", "c-1"));
        // Assigned cards move to done too (the agent that finished the work
        // usually still owns the card), so unlike dispatch this ignores it.
        assert_eq!(moved(Value::Null, json!("a-1")), landed("b-1", "c-1"));
        // A column that spawns its own agent for the ticket is left alone.
        assert_eq!(moved(json!("reviewer"), Value::Null), None);
        // Only moves: a create or an unblock is not a completion.
        for kind in ["task.created", "task.unblocked", "task.dequeued"] {
            assert_eq!(
                from_event(&event(
                    kind,
                    payload(Value::Null, json!("lint"), Value::Null, Value::Null),
                ))
                .and_then(|r| r.completion),
                None,
                "{kind} is not a completion"
            );
        }
        // Not an entry event at all, and not an event at all.
        assert_eq!(
            from_event(&json!({"jsonrpc": "2.0", "id": 1, "result": {}})),
            None
        );
        assert_eq!(from_event(&Value::Null), None);
    }

    /// The bug #21 names: one `task.moved` into a script-bound column used to
    /// put *two* messages on the channel because two parsers each saw the same
    /// line. One event, one request, both facets.
    #[test]
    fn a_move_into_a_script_column_is_one_request_carrying_both_facets() {
        let request = from_event(&event(
            "task.moved",
            payload(Value::Null, json!("lint"), Value::Null, Value::Null),
        ))
        .expect("a script-bound move dispatches");
        assert_eq!(
            request,
            DispatchRequest {
                task: "t-1".into(),
                automation: script_binding("lint", "c-1"),
                completion: landed("b-1", "c-1"),
            }
        );
        assert_eq!(
            resolve(&request, false),
            Outcome::Ran(vec![Step::Script, Step::Reap]),
            "the script runs first, then the same move is checked for completion"
        );
    }

    #[test]
    fn routing_is_one_step_per_facet_in_a_fixed_order() {
        let request = |automation, completion| DispatchRequest {
            task: "t-1".into(),
            automation,
            completion,
        };
        assert_eq!(
            resolve(&request(agent_binding("worker"), None), false),
            Outcome::Ran(vec![Step::Agent])
        );
        assert_eq!(
            resolve(&request(script_binding("lint", "c-1"), None), false),
            Outcome::Ran(vec![Step::Script])
        );
        assert_eq!(
            resolve(&request(None, landed("b-1", "c-9")), false),
            Outcome::Ran(vec![Step::Reap])
        );
        // Expressible but never emitted: a request asking for nothing runs
        // nothing rather than panicking.
        assert_eq!(resolve(&request(None, None), false), Outcome::Ran(vec![]));
    }

    /// A drain beats every facet: nothing runs, and the whole request — not a
    /// step list — is what gets parked, so the next bridge replays the entry
    /// the daemon will never emit again.
    #[test]
    fn a_draining_swap_defers_instead_of_running_anything() {
        for automation in [None, agent_binding("worker"), script_binding("lint", "c-1")] {
            for completion in [None, landed("b-1", "c-9")] {
                let request = DispatchRequest {
                    task: "t-1".into(),
                    automation: automation.clone(),
                    completion: completion.clone(),
                };
                assert_eq!(resolve(&request, true), Outcome::Deferred);
            }
        }
    }

    #[test]
    fn a_parked_request_survives_the_round_trip_to_disk() {
        let request = DispatchRequest {
            task: "t-1".into(),
            automation: script_binding("lint", "c-1"),
            completion: landed("b-1", "c-1"),
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(
            serde_json::from_str::<DispatchRequest>(&text).unwrap(),
            request
        );
    }

    /// The swap that ships #21 parks in the old shape and replays in the new
    /// one, so the old shape has to still read.
    #[test]
    fn a_request_parked_by_an_older_bridge_still_replays() {
        let legacy = |v: Value| serde_json::from_value::<DispatchRequest>(v).unwrap();
        assert_eq!(
            legacy(json!({"agent": {"task": "t-1", "definition": "worker"}})),
            DispatchRequest {
                task: "t-1".into(),
                automation: agent_binding("worker"),
                completion: None,
            }
        );
        assert_eq!(
            legacy(json!({"script": {"task": "t-1", "script": "lint", "column": "c-1"}})),
            DispatchRequest {
                task: "t-1".into(),
                automation: script_binding("lint", "c-1"),
                completion: None,
            }
        );
        assert_eq!(
            legacy(json!({"done": {"task": "t-1", "board": "b-1", "column": "c-9"}})),
            DispatchRequest {
                task: "t-1".into(),
                automation: None,
                completion: landed("b-1", "c-9"),
            }
        );
        // Anything else is not a dispatch; `read_deferred` drops it.
        assert!(serde_json::from_value::<DispatchRequest>(json!({"nope": 1})).is_err());
    }
}
