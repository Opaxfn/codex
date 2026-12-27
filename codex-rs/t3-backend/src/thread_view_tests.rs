use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ThreadResumeResponse;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

const AT: &str = "2026-12-26T05:34:00.000Z";

fn projection() -> Value {
    json!({
        "thread": {
            "id": "997f1d08-39fd-42e9-86b8-2849aac8fb3f", "title": "Hello", "projectId": "p",
            "modelSelection": {"instanceId": "codex", "model": "gpt"}, "runtimeMode": "full-access",
            "interactionMode": "default", "worktreePath": null, "branch": null, "createdAt": AT, "updatedAt": AT,
        },
        "runs": [run(1, "completed")], "runtimeRequests": [],
        "turnItems": [
            item("u1", 1, json!({"type": "user_message", "messageId": "m1", "text": "hi"})),
            item("a1", 1, json!({"type": "assistant_message", "text": "hello", "streaming": false})),
            item("c1", 1, json!({"type": "command_execution", "input": "ls", "output": "a", "exitCode": 0})),
            item("f1", 1, json!({"type": "file_change", "fileName": "/a", "diffStr": "+x", "operation": "create"})),
            item("t1", 1, json!({"type": "dynamic_tool", "toolName": "read", "input": {}, "output": "ok"})),
        ],
    })
}

fn run(ordinal: u64, status: &str) -> Value {
    json!({
        "id": format!("run-{ordinal}"), "ordinal": ordinal, "status": status,
        "userMessageId": format!("m{ordinal}"), "requestedAt": AT, "startedAt": AT,
        "completedAt": (status == "completed").then_some(AT),
    })
}

fn item(id: &str, turn: u64, fields: Value) -> Value {
    let mut item = json!({
        "id": id, "runId": format!("run-{turn}"), "status": "completed", "startedAt": AT, "completedAt": AT,
    });
    for (key, value) in fields.as_object().unwrap() {
        item[key] = value.clone();
    }
    item
}

fn loaded() -> ThreadView {
    let mut view = ThreadView {
        project_root: "/work".to_string(),
        ..Default::default()
    };
    view.load(&projection());
    view
}

fn event(kind: &str, payload: Value) -> Value {
    json!({"type": kind, "payload": payload})
}

/// Checks outputs against the real protocol types and returns their method names.
fn methods(outputs: &[Output]) -> Vec<&str> {
    outputs
        .iter()
        .map(|output| match output {
            Output::Notify(method, params) => {
                let message = json!({"method": method, "params": params});
                serde_json::from_value::<ServerNotification>(message).unwrap();
                *method
            }
            Output::Ask { method, params, .. } => {
                let message = json!({"id": "1", "method": method, "params": params});
                serde_json::from_value::<ServerRequest>(message).unwrap();
                *method
            }
            Output::TurnAccepted { .. } => "accepted",
            Output::AskResolved { .. } => "resolved",
        })
        .collect()
}

#[test]
fn history_matches_the_app_server_schema() {
    let view = loaded();
    let thread = translate::thread(&view.thread, "/work", view.turns(), false);
    let response = translate::thread_response(thread, &view.thread);
    let response = serde_json::from_value::<ThreadResumeResponse>(response).unwrap();
    assert_eq!(response.thread.turns.len(), 1);
    assert_eq!(response.thread.turns[0].items.len(), 5);
}

#[test]
fn a_live_turn_streams_only_new_text() {
    let mut view = loaded();
    view.awaiting.insert("m2".to_string());
    assert_eq!(
        methods(&view.apply(&event("run.created", run(2, "running")))),
        ["accepted", "thread/status/changed", "turn/started"]
    );
    let text = |text: &str, streaming: bool| {
        let status = if streaming { "running" } else { "completed" };
        let fields = json!({"type": "assistant_message", "text": text, "streaming": streaming, "status": status});
        event("turn-item.updated", item("a2", 2, fields))
    };
    assert_eq!(
        methods(&view.apply(&text("Hel", true))),
        ["item/started", "item/agentMessage/delta"]
    );
    let outputs = view.apply(&text("Hello", false));
    assert_eq!(
        methods(&outputs),
        ["item/agentMessage/delta", "item/completed"]
    );
    let Output::Notify(_, params) = &outputs[0] else {
        panic!("expected a delta");
    };
    assert_eq!(params["delta"], "lo");
    assert_eq!(
        methods(&view.apply(&event("run.updated", run(2, "completed")))),
        ["turn/completed", "thread/status/changed"]
    );
}

#[test]
fn a_reconnect_announces_only_what_was_missed() {
    let mut view = loaded();
    assert_eq!(methods(&view.reconcile(&projection())), Vec::<&str>::new());
    let mut later = projection();
    later["runs"]
        .as_array_mut()
        .unwrap()
        .push(run(2, "completed"));
    let answer = json!({"type": "assistant_message", "text": "done", "streaming": false});
    later["turnItems"]
        .as_array_mut()
        .unwrap()
        .push(item("a2", 2, answer));
    assert_eq!(
        methods(&view.reconcile(&later)),
        [
            "thread/status/changed",
            "turn/started",
            "item/started",
            "item/agentMessage/delta",
            "item/completed",
            "turn/completed",
            "thread/status/changed",
        ]
    );
}

#[test]
fn approvals_are_asked_once_and_cleared_when_answered_elsewhere() {
    let mut view = loaded();
    let request = |status: &str| {
        event(
            "runtime-request.updated",
            json!({"id": "r1", "kind": "command", "status": status}),
        )
    };
    assert_eq!(
        methods(&view.apply(&request("pending"))),
        Vec::<&str>::new()
    );
    let fields = json!({"type": "approval_request", "requestId": "r1", "prompt": "rm a", "status": "waiting"});
    let shown = event("turn-item.updated", item("q1", 1, fields));
    assert_eq!(
        methods(&view.apply(&shown)),
        ["item/commandExecution/requestApproval"]
    );
    assert_eq!(methods(&view.apply(&shown)), Vec::<&str>::new());
    assert_eq!(methods(&view.apply(&request("resolved"))), ["resolved"]);
}

#[test]
fn questions_match_the_app_server_schema() {
    let mut view = loaded();
    view.apply(&event(
        "runtime-request.updated",
        json!({"id": "r1", "kind": "user_input", "status": "pending"}),
    ));
    let fields = json!({"type": "user_input_request", "requestId": "r1", "status": "waiting", "questions": [
        {"id": "q", "header": "Pick", "question": "Which?", "options": [{"label": "A", "description": "First"}]},
    ]});
    let outputs = view.apply(&event("turn-item.updated", item("q1", 1, fields)));
    assert_eq!(methods(&outputs), ["item/tool/requestUserInput"]);
}
