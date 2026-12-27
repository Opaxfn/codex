//! Tracks one subscribed T3 thread and turns its updates into app-server notifications.

use std::collections::HashMap;
use std::collections::HashSet;

use serde_json::Value;
use serde_json::json;

use crate::translate;
use crate::translate::array;

/// Something the connection must send to the UI, in order.
#[derive(Debug, PartialEq)]
pub enum Output {
    Notify(&'static str, Value),
    /// Answers the `turn/start` whose prompt became this turn.
    TurnAccepted {
        message_id: String,
        turn: Value,
    },
    /// Asks the user to answer a T3 runtime request.
    Ask {
        t3_request_id: String,
        method: &'static str,
        params: Value,
    },
    /// The request was answered elsewhere, such as from a phone.
    AskResolved {
        t3_request_id: String,
    },
}

#[derive(Default)]
struct ItemProgress {
    started: bool,
    completed: bool,
    text: String,
}

#[derive(Default)]
pub struct ThreadView {
    pub thread: Value,
    pub project_root: String,
    runs: Vec<Value>,
    items: Vec<Value>,
    progress: HashMap<String, ItemProgress>,
    turns_started: HashSet<String>,
    turns_completed: HashSet<String>,
    requests: HashMap<String, Value>,
    asked: HashSet<String>,
    /// `turn/start` prompts whose T3 run has not appeared yet.
    pub awaiting: HashSet<String>,
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().unwrap_or_default().to_string()
}

fn upsert(records: &mut Vec<Value>, record: Value) {
    match records.iter_mut().find(|known| known["id"] == record["id"]) {
        Some(known) => *known = record,
        None => records.push(record),
    }
}

impl ThreadView {
    pub fn id(&self) -> &Value {
        &self.thread["id"]
    }

    pub fn cwd(&self) -> &str {
        self.thread["worktreePath"]
            .as_str()
            .unwrap_or(&self.project_root)
    }

    /// The run currently executing, if any.
    pub fn active_run(&self) -> Option<&Value> {
        self.runs
            .iter()
            .rev()
            .find(|run| translate::turn_status(run) == Some("inProgress"))
    }

    /// Loads history without announcing it. The caller returns it from `turns`.
    pub fn load(&mut self, projection: &Value) {
        self.replace(projection);
        for run in &self.runs {
            match translate::turn_status(run) {
                None => {}
                Some("inProgress") => {
                    self.turns_started.insert(id_of(run));
                }
                Some(_) => {
                    self.turns_started.insert(id_of(run));
                    self.turns_completed.insert(id_of(run));
                }
            }
        }
        for item in &self.items {
            self.progress.insert(
                id_of(item),
                ItemProgress {
                    started: true,
                    completed: translate::item_finished(item),
                    text: item["text"].as_str().unwrap_or_default().to_string(),
                },
            );
        }
    }

    /// Announces whatever a fresh snapshot has that was not announced yet.
    pub fn reconcile(&mut self, projection: &Value) -> Vec<Output> {
        self.replace(projection);
        let mut out = Vec::new();
        for run in self.runs.clone() {
            // Close a turn only after its items below have been announced.
            if translate::turn_status(&run) == Some("inProgress")
                || self
                    .awaiting
                    .contains(run["userMessageId"].as_str().unwrap_or_default())
                || !self.turns_started.contains(&id_of(&run))
            {
                self.start_turn(&run, &mut out);
            }
        }
        for item in self.items.clone() {
            self.advance_item(&item, &mut out);
        }
        for run in self.runs.clone() {
            self.finish_turn(&run, &mut out);
        }
        out.extend(self.pending_asks());
        out
    }

    fn replace(&mut self, projection: &Value) {
        self.thread = projection["thread"].clone();
        self.runs = array(&projection["runs"]).to_vec();
        self.runs.sort_by_key(|run| run["ordinal"].as_u64());
        self.items = match array(&projection["visibleTurnItems"]) {
            [] => array(&projection["turnItems"]).to_vec(),
            visible => visible.iter().map(|row| row["item"].clone()).collect(),
        };
        self.requests = array(&projection["runtimeRequests"])
            .iter()
            .map(|request| (id_of(request), request.clone()))
            .collect();
    }

    pub fn turns(&self) -> Vec<Value> {
        let mut turns = Vec::new();
        let mut order = Vec::<&str>::new();
        let mut grouped = HashMap::<&str, Vec<&Value>>::new();
        for item in &self.items {
            // Items without a run belong to whatever turn precedes them.
            let Some(run) = item["runId"].as_str().or(order.last().copied()) else {
                continue;
            };
            if !grouped.contains_key(run) {
                order.push(run);
            }
            grouped.entry(run).or_default().push(item);
        }
        for run_id in order {
            let items = grouped
                .remove(run_id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|item| translate::item(item, self.cwd()))
                .collect();
            match self.runs.iter().find(|run| run["id"] == run_id) {
                Some(run) if translate::turn_status(run).is_none() => {}
                Some(run) => turns.push(translate::turn(run, items, self.failure(run))),
                // Inherited from the thread this one was forked from.
                None => turns.push(translate::turn(
                    &json!({"id": run_id, "status": "completed"}),
                    items,
                    None,
                )),
            }
        }
        turns
    }

    /// Applies one T3 domain event.
    pub fn apply(&mut self, event: &Value) -> Vec<Output> {
        let payload = &event["payload"];
        let mut out = Vec::new();
        match event["type"].as_str().unwrap_or_default() {
            "run.created" | "run.updated" => {
                upsert(&mut self.runs, payload.clone());
                self.start_turn(payload, &mut out);
                self.finish_turn(payload, &mut out);
            }
            "turn-item.updated" => {
                upsert(&mut self.items, payload.clone());
                self.advance_item(payload, &mut out);
            }
            "runtime-request.updated" => {
                let id = id_of(payload);
                if payload["status"] != "pending" && self.asked.remove(&id) {
                    out.push(Output::AskResolved {
                        t3_request_id: id.clone(),
                    });
                }
                self.requests.insert(id, payload.clone());
            }
            "provider-turn.updated" => self.token_usage(payload, &mut out),
            "plan.updated" => self.plan(payload, &mut out),
            _ if payload["id"] == *self.id() && payload["title"].is_string() => {
                if payload["title"] != self.thread["title"] {
                    out.push(Output::Notify(
                        "thread/name/updated",
                        json!({"threadId": self.id(), "threadName": payload["title"]}),
                    ));
                }
                self.thread = payload.clone();
            }
            _ => {}
        }
        out.extend(self.pending_asks());
        out
    }

    fn failure(&self, run: &Value) -> Option<String> {
        (translate::turn_status(run) == Some("failed")).then(|| {
            self.items
                .iter()
                .rev()
                .find(|item| item["type"] == "error" && item["runId"] == run["id"])
                .and_then(|item| item["failure"]["message"].as_str())
                .unwrap_or("the turn failed; open the thread in T3 for details")
                .to_string()
        })
    }

    fn start_turn(&mut self, run: &Value, out: &mut Vec<Output>) {
        let message_id = run["userMessageId"].as_str().unwrap_or_default();
        if self.awaiting.remove(message_id) {
            let mut turn = translate::turn(run, Vec::new(), None);
            turn["status"] = json!("inProgress");
            out.push(Output::TurnAccepted {
                message_id: message_id.to_string(),
                turn,
            });
        }
        if translate::turn_status(run).is_none() || !self.turns_started.insert(id_of(run)) {
            return;
        }
        let mut turn = translate::turn(run, Vec::new(), None);
        turn["status"] = json!("inProgress");
        out.push(Output::Notify(
            "thread/status/changed",
            json!({"threadId": self.id(), "status": {"type": "active", "activeFlags": []}}),
        ));
        out.push(Output::Notify(
            "turn/started",
            json!({"threadId": self.id(), "turn": turn}),
        ));
    }

    fn finish_turn(&mut self, run: &Value, out: &mut Vec<Output>) {
        if matches!(translate::turn_status(run), None | Some("inProgress"))
            || !self.turns_completed.insert(id_of(run))
        {
            return;
        }
        let turn = translate::turn(run, Vec::new(), self.failure(run));
        out.push(Output::Notify(
            "turn/completed",
            json!({"threadId": self.id(), "turn": turn}),
        ));
        if self.active_run().is_none() {
            out.push(Output::Notify(
                "thread/status/changed",
                json!({"threadId": self.id(), "status": {"type": "idle"}}),
            ));
        }
    }

    fn advance_item(&mut self, source: &Value, out: &mut Vec<Output>) {
        let Some(item) = translate::item(source, self.cwd()) else {
            return;
        };
        let turn_id = &source["runId"];
        if !turn_id.is_string() {
            return;
        }
        let thread_id = self.thread["id"].clone();
        let progress = self.progress.entry(id_of(source)).or_default();
        if progress.completed {
            return;
        }
        let delta_method = match source["type"].as_str() {
            Some("assistant_message") => Some("item/agentMessage/delta"),
            Some("reasoning") => Some("item/reasoning/summaryTextDelta"),
            _ => None,
        };
        if !progress.started {
            progress.started = true;
            let mut initial = item.clone();
            match delta_method {
                Some("item/agentMessage/delta") => initial["text"] = json!(""),
                Some(_) => initial["summary"] = json!([]),
                None => {}
            }
            out.push(Output::Notify(
                "item/started",
                json!({
                    "item": initial, "threadId": thread_id, "turnId": turn_id,
                    "startedAtMs": item["startedAtMs"].as_i64().unwrap_or(0),
                }),
            ));
        }
        if let Some(method) = delta_method {
            let text = source["text"].as_str().unwrap_or_default();
            // T3 sends the whole text each time. A rewrite waits for the completed item.
            if let Some(delta) = text.strip_prefix(progress.text.as_str())
                && !delta.is_empty()
            {
                let mut params = json!({
                    "threadId": thread_id, "turnId": turn_id, "itemId": source["id"], "delta": delta,
                });
                if source["type"] == "reasoning" {
                    params["summaryIndex"] = json!(0);
                }
                out.push(Output::Notify(method, params));
                progress.text = text.to_string();
            }
        }
        if translate::item_finished(source) {
            progress.completed = true;
            out.push(Output::Notify(
                "item/completed",
                json!({
                    "item": item, "threadId": thread_id, "turnId": turn_id,
                    "completedAtMs": item["completedAtMs"].as_i64().unwrap_or(0),
                }),
            ));
        }
    }

    fn token_usage(&self, provider_turn: &Value, out: &mut Vec<Output>) {
        let usage = &provider_turn["tokenUsage"];
        let (Some(used), Some(run)) = (usage["usedTokens"].as_i64(), self.active_run()) else {
            return;
        };
        let count = |key: &str| usage[key].as_i64().unwrap_or(0);
        let breakdown = json!({
            "totalTokens": used, "inputTokens": count("inputTokens"),
            "cachedInputTokens": count("cachedInputTokens"), "cacheWriteInputTokens": 0,
            "outputTokens": count("outputTokens"),
            "reasoningOutputTokens": count("reasoningOutputTokens"),
        });
        out.push(Output::Notify(
            "thread/tokenUsage/updated",
            json!({
                "threadId": self.id(), "turnId": run["id"],
                "tokenUsage": {"total": breakdown, "last": breakdown, "modelContextWindow": usage["maxTokens"]},
            }),
        ));
    }

    fn plan(&self, plan: &Value, out: &mut Vec<Output>) {
        let steps = array(&plan["steps"]);
        if steps.is_empty() || !plan["runId"].is_string() {
            return;
        }
        let steps = steps
            .iter()
            .map(|step| {
                let status = match step["status"].as_str() {
                    Some("completed") => "completed",
                    Some("running" | "in_progress" | "inProgress") => "inProgress",
                    _ => "pending",
                };
                let text = step["step"]
                    .as_str()
                    .or(step["text"].as_str())
                    .unwrap_or("");
                json!({"step": text, "status": status})
            })
            .collect::<Vec<_>>();
        out.push(Output::Notify(
            "turn/plan/updated",
            json!({
                "threadId": self.id(), "turnId": plan["runId"],
                "explanation": plan["explanation"], "plan": steps,
            }),
        ));
    }

    /// Requests that are pending, have their question text, and were not asked yet.
    pub fn pending_asks(&mut self) -> Vec<Output> {
        let mut out = Vec::new();
        for (id, request) in &self.requests {
            if request["status"] != "pending" || self.asked.contains(id) {
                continue;
            }
            let Some(item) = self.items.iter().find(|item| item["requestId"] == **id) else {
                continue;
            };
            let base = json!({
                "threadId": self.thread["id"], "turnId": item["runId"].as_str().unwrap_or_default(),
                "itemId": item["id"], "startedAtMs": translate::millis(&item["startedAt"]).unwrap_or(0),
            });
            let (method, params) = ask(request, item, base, self.cwd());
            out.push(Output::Ask {
                t3_request_id: id.clone(),
                method,
                params,
            });
        }
        for output in &out {
            if let Output::Ask { t3_request_id, .. } = output {
                self.asked.insert(t3_request_id.clone());
            }
        }
        out
    }
}

fn ask(request: &Value, item: &Value, mut params: Value, cwd: &str) -> (&'static str, Value) {
    if request["kind"] == "user_input" {
        let questions = array(&item["questions"])
            .iter()
            .map(|q| {
                json!({
                    "id": q["id"], "header": q["header"], "question": q["question"],
                    "isOther": q["allowCustomAnswer"] != false, "isSecret": false,
                    "options": array(&q["options"])
                        .iter()
                        .map(|o| json!({"label": o["label"], "description": o["description"]}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        params["questions"] = json!(questions);
        params["isBlocking"] = json!(true);
        params["autoResolutionMs"] = Value::Null;
        return ("item/tool/requestUserInput", params);
    }
    let prompt = &item["prompt"];
    let reason = &item["reason"];
    if request["kind"] == "file-change" {
        params["reason"] = if reason.is_string() {
            reason.clone()
        } else {
            prompt.clone()
        };
        return ("item/fileChange/requestApproval", params);
    }
    params["kind"] = json!("command");
    params["environmentId"] = Value::Null;
    params["cwd"] = json!(cwd);
    params["command"] = if prompt.is_string() {
        prompt.clone()
    } else {
        json!(format!(
            "{} request",
            request["kind"].as_str().unwrap_or("unknown")
        ))
    };
    params["reason"] = reason.clone();
    ("item/commandExecution/requestApproval", params)
}

#[cfg(test)]
#[path = "thread_view_tests.rs"]
mod tests;
