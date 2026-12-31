//! Serves the app-server protocol to one UI connection, backed by T3.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;
use std::time::Duration;

use futures::SinkExt;
use futures::StreamExt;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use crate::t3_client::Reply;
use crate::t3_client::T3Client;
use crate::thread_view::Output;
use crate::thread_view::ThreadView;
use crate::translate;
use crate::translate::RuntimeMode;
use crate::translate::array;

const METHOD_NOT_FOUND: i64 = -32601;
const REQUEST_FAILED: i64 = -32000;
const TURN_START_TIMEOUT: Duration = Duration::from_secs(60);

struct RpcError {
    code: i64,
    message: String,
}

impl From<anyhow::Error> for RpcError {
    fn from(error: anyhow::Error) -> Self {
        failed(format!("{error:#}"))
    }
}

fn failed(message: impl Into<String>) -> RpcError {
    RpcError {
        code: REQUEST_FAILED,
        message: message.into(),
    }
}

type RpcResult = Result<Value, RpcError>;

struct Watched {
    view: ThreadView,
    task: Option<AbortHandle>,
}

/// A request sent to the UI, waiting for the user's answer.
struct Asked {
    thread_id: String,
    t3_request_id: String,
    method: &'static str,
}

#[derive(Default)]
struct State {
    threads: HashMap<String, Watched>,
    /// Threads the UI opened that T3 only creates with their first message.
    drafts: HashMap<String, Value>,
    /// Request IDs of `turn/start` calls, by message ID.
    turn_starts: HashMap<String, Value>,
    asked: HashMap<String, Asked>,
}

struct Session {
    t3: T3Client,
    out: mpsc::UnboundedSender<Value>,
    state: Mutex<State>,
    verbose: bool,
}

pub async fn serve(
    stream: codex_uds::UnixStream,
    t3: T3Client,
    verbose: bool,
) -> anyhow::Result<()> {
    let (mut sink, mut source) = accept_async(stream).await?.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if sink.send(Message::text(message.to_string())).await.is_err() {
                return;
            }
        }
    });
    let session = Arc::new(Session {
        t3,
        out,
        state: Mutex::default(),
        verbose,
    });
    while let Some(Ok(frame)) = source.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        let Ok(message) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        session.clone().receive(message);
    }
    for watched in session.state().threads.values() {
        if let Some(task) = &watched.task {
            task.abort();
        }
    }
    writer.abort();
    Ok(())
}

impl Session {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: Value) {
        let _ = self.out.send(message);
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"method": method, "params": params}));
    }

    fn respond(&self, id: Value, result: RpcResult) {
        self.send(match result {
            Ok(result) => json!({"id": id, "result": result}),
            Err(RpcError { code, message }) => {
                json!({"id": id, "error": {"code": code, "message": message}})
            }
        });
    }

    fn receive(self: Arc<Self>, message: Value) {
        let id = message["id"].clone();
        let Some(method) = message["method"].as_str().map(str::to_string) else {
            tokio::spawn(async move { self.answered(message).await });
            return;
        };
        if id.is_null() {
            return;
        }
        tokio::spawn(async move {
            let params = &message["params"];
            // `turn/start` is answered when its run appears in the thread's stream.
            let result = if method == "turn/start" {
                match self.turn_start(&id, params).await {
                    Ok(()) => return,
                    Err(error) => Err(error),
                }
            } else {
                self.handle(&method, params).await
            };
            if self.verbose
                && let Err(error) = &result
            {
                eprintln!("{method}: {} {}", error.code, error.message);
            }
            self.respond(id, result);
        });
    }

    async fn handle(self: &Arc<Self>, method: &str, params: &Value) -> RpcResult {
        let empty_list = || Ok(json!({"data": [], "nextCursor": null}));
        match method {
            "initialize" => Ok(json!({
                "userAgent": concat!("codex-t3-backend/", env!("CARGO_PKG_VERSION")),
                "codexHome": "/", "platformFamily": "unix", "platformOs": "linux",
            })),
            "account/read" => {
                Ok(json!({"account": null, "userId": null, "requiresOpenaiAuth": false}))
            }
            "configRequirements/read" => {
                Ok(json!({"supportsIndependentSpeedModes": null, "requirements": null}))
            }
            // The ids the permission menu knows. `RuntimeMode::from_params` turns each
            // choice into the T3 mode to save.
            "permissionProfile/list" => Ok(json!({"data": [
                {"id": ":read-only", "description": null, "allowed": true},
                {"id": ":workspace", "description": null, "allowed": true},
                {"id": ":danger-full-access", "description": null, "allowed": true},
            ], "nextCursor": null})),
            // Folder trust only gates local config loading, which T3 owns. The user already
            // chose these folders by adding them to T3 as projects.
            "config/read" => {
                let shell = self.shell().await?;
                let mut projects = serde_json::Map::new();
                if let Some(cwd) = params["cwd"].as_str()
                    && choose_project(&shell, Some(cwd)).is_ok()
                {
                    projects.insert(cwd.to_string(), json!({"trust_level": "trusted"}));
                }
                Ok(json!({"config": {"projects": projects}, "origins": {}, "layers": []}))
            }
            "collaborationMode/list" => Ok(json!({"data": [
                {"name": "Plan", "mode": "plan", "model": null, "reasoning_effort": null},
                {"name": "Default", "mode": "default", "model": null, "reasoning_effort": null},
            ]})),
            "skills/list" | "thread/loaded/list" | "mcpServerStatus/list" | "hooks/list" => {
                empty_list()
            }
            "model/list" => {
                let config = self.config().await?;
                Ok(json!({"data": translate::models(&config), "nextCursor": null}))
            }
            "thread/list" => self.thread_list(params).await,
            "thread/start" => self.thread_start(params).await,
            "thread/resume" => self.thread_resume(params).await,
            "thread/read" => self.thread_read(params).await,
            "thread/turns/list" => {
                let mut turns = self.turns(params).await?;
                if params["sortDirection"] != "asc" {
                    turns.reverse();
                }
                Ok(
                    json!({"data": turns, "itemsRevision": null, "nextCursor": null, "backwardsCursor": null}),
                )
            }
            "thread/items/list" => self.thread_items(params).await,
            "thread/fork" => self.thread_fork(params).await,
            "thread/settings/update" => {
                self.apply_settings(params).await?;
                Ok(json!({}))
            }
            "thread/unsubscribe" => {
                let watched = self.state().threads.remove(thread_id(params)?);
                let status = if let Some(watched) = watched {
                    if let Some(task) = watched.task {
                        task.abort();
                    }
                    "unsubscribed"
                } else {
                    "notSubscribed"
                };
                Ok(json!({"status": status}))
            }
            "thread/name/set" => {
                let command = json!({"type": "thread.metadata.update", "title": params["name"]});
                self.thread_command(params, command).await
            }
            "thread/archive" => {
                self.thread_command(params, json!({"type": "thread.archive"}))
                    .await
            }
            "thread/unarchive" => {
                self.thread_command(params, json!({"type": "thread.unarchive"}))
                    .await?;
                self.thread_read(params).await
            }
            "thread/delete" => {
                self.thread_command(params, json!({"type": "thread.delete"}))
                    .await
            }
            "turn/interrupt" => {
                let command = json!({"type": "run.interrupt", "runId": params["turnId"]});
                self.thread_command(params, command).await
            }
            "turn/steer" => {
                let text = translate::input_text(&params["input"]).map_err(failed)?;
                let run = &params["expectedTurnId"];
                let message = message_id(params);
                let attachments = self
                    .attachments(thread_id(params)?, &message, &params["input"])
                    .await?;
                let command = json!({
                    "type": "message.dispatch", "createdBy": "user", "creationSource": "web",
                    "messageId": message, "text": text, "attachments": attachments,
                    "dispatchMode": {"type": "steer_active", "targetRunId": run},
                });
                self.thread_command(params, command).await?;
                Ok(json!({"turnId": run}))
            }
            _ => Err(RpcError {
                code: METHOD_NOT_FOUND,
                message: format!("{method} is not available with T3"),
            }),
        }
    }

    async fn config(&self) -> anyhow::Result<Value> {
        self.t3.call("server.getConfig", json!({})).await
    }

    async fn shell(&self) -> anyhow::Result<Value> {
        let mut item = self
            .t3
            .first("orchestration.subscribeShell", json!({}), "snapshot")
            .await?;
        Ok(item["snapshot"].take())
    }

    /// Stores the input's images on T3 and returns the references a message carries.
    async fn attachments(
        &self,
        thread_id: &str,
        message: &str,
        input: &Value,
    ) -> Result<Value, RpcError> {
        let mut uploads = Vec::new();
        for part in array(input) {
            let url = match part["type"].as_str() {
                Some("image") => part["url"].as_str().unwrap_or_default().to_string(),
                Some("localImage") => {
                    let path = part["path"].as_str().unwrap_or_default();
                    let bytes = tokio::fs::read(path)
                        .await
                        .map_err(|error| failed(format!("cannot read {path}: {error}")))?;
                    translate::image_data_url(&bytes).map_err(failed)?
                }
                _ => continue,
            };
            uploads.push(translate::image_upload(&url, uploads.len() + 1).map_err(failed)?);
        }
        if uploads.is_empty() {
            return Ok(json!([]));
        }
        let mut stored = self
            .t3
            .call(
                "assets.persistChatAttachments",
                json!({"threadId": thread_id, "messageId": message, "attachments": uploads}),
            )
            .await?;
        Ok(stored["attachments"].take())
    }

    async fn thread_command(&self, params: &Value, mut command: Value) -> RpcResult {
        command["threadId"] = json!(thread_id(params)?);
        self.t3.dispatch(command).await?;
        Ok(json!({}))
    }

    async fn thread_list(&self, params: &Value) -> RpcResult {
        let rows;
        let shell = self.shell().await?;
        if params["archived"] == true {
            rows = self
                .t3
                .call("orchestration.getArchivedShellSnapshot", json!({}))
                .await?;
        } else {
            rows = shell.clone();
        }
        let term = params["searchTerm"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        let cwds = match &params["cwd"] {
            Value::Array(cwds) => cwds.clone(),
            Value::Null => Vec::new(),
            cwd => vec![cwd.clone()],
        };
        let mut threads = array(&rows["threads"])
            .iter()
            .filter_map(|row| {
                let root = project_root(&shell, &row["projectId"]);
                let active = !row["activeRunId"].is_null();
                let thread = translate::thread(row, root, vec![], active);
                // A project's threads include the ones T3 runs in separate worktrees.
                let listed =
                    cwds.is_empty() || cwds.iter().any(|cwd| *cwd == thread["cwd"] || cwd == root);
                listed.then_some(thread)
            })
            .filter(|thread| {
                let name = thread["name"].as_str().unwrap_or_default();
                name.to_lowercase().contains(&term)
            })
            .collect::<Vec<_>>();
        threads.sort_by_key(|thread| std::cmp::Reverse(thread["updatedAt"].as_i64()));
        if params["sortDirection"] == "asc" {
            threads.reverse();
        }
        // The cursor is an offset into this freshly sorted list.
        let start = params["cursor"]
            .as_str()
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let limit = params["limit"].as_u64().unwrap_or(50) as usize;
        let total = threads.len();
        let page = threads
            .into_iter()
            .skip(start)
            .take(limit)
            .collect::<Vec<_>>();
        let end = start + page.len();
        Ok(json!({
            "data": page, "backwardsCursor": null,
            "nextCursor": (end < total).then(|| end.to_string()),
        }))
    }

    async fn thread_start(&self, params: &Value) -> RpcResult {
        // The UI uses hidden threads for chores such as titles. T3 has no hidden threads and
        // writes its own titles, so these would pile up in the user's thread list.
        if params["ephemeral"] == true {
            return Err(failed("temporary threads are not available with T3"));
        }
        let (shell, config) = tokio::try_join!(self.shell(), self.config())?;
        let project = choose_project(&shell, params["cwd"].as_str())?;
        let base = match &project["defaultModelSelection"] {
            Value::Null => translate::default_selection(&config)
                .ok_or_else(|| failed("no provider is enabled on this T3 environment"))?,
            selection => selection.clone(),
        };
        // The UI leaves a remote server to pick permissions, so this is what new threads get.
        let mode = RuntimeMode::from_params(params).unwrap_or(RuntimeMode::FullAccess);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let draft = json!({
            "id": uuid::Uuid::new_v4().to_string(), "projectId": project["id"],
            "modelSelection": translate::select_model(&config, &base, params),
            "runtimeMode": mode.as_str(), "interactionMode": "default",
            "worktreePath": null, "branch": null,
        });
        let root = project["workspaceRoot"].as_str().unwrap_or("/");
        let mut thread = translate::thread(&draft, root, vec![], /*active*/ false);
        thread["preview"] = json!("");
        for key in ["createdAt", "updatedAt", "recencyAt"] {
            thread[key] = json!(now);
        }
        let id = draft["id"].as_str().unwrap_or_default().to_string();
        let response = translate::thread_response(thread.clone(), &draft);
        self.state().drafts.insert(id, draft);
        self.notify("thread/started", json!({"thread": thread}));
        Ok(response)
    }

    async fn thread_resume(self: &Arc<Self>, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        if self.state().drafts.contains_key(id) {
            return Err(failed("this thread has no messages yet"));
        }
        self.watch(id, /*announce_history*/ false).await?;
        let mut state = self.state();
        let watched = state
            .threads
            .get_mut(id)
            .ok_or_else(|| failed("the thread was closed"))?;
        let view = &watched.view;
        let turns = if params["excludeTurns"] == true {
            vec![]
        } else {
            view.turns()
        };
        let thread = translate::thread(
            &view.thread,
            &view.project_root,
            turns,
            view.active_run().is_some(),
        );
        let response = translate::thread_response(thread, &view.thread);
        let asks = watched.view.pending_asks();
        drop(state);
        // The UI only accepts questions about a thread it has already opened.
        let session = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            session.emit(&id, asks);
        });
        Ok(response)
    }

    /// Reads a thread without staying subscribed to it.
    async fn read_view(&self, id: &str) -> anyhow::Result<ThreadView> {
        let input = json!({"threadId": id});
        let (snapshot, shell) = tokio::try_join!(
            self.t3
                .first("orchestration.subscribeThread", input, "snapshot"),
            self.shell()
        )?;
        let mut view = ThreadView::default();
        view.load(&snapshot["projection"]);
        view.project_root = project_root(&shell, &view.thread["projectId"]).to_string();
        Ok(view)
    }

    async fn turns(&self, params: &Value) -> Result<Vec<Value>, RpcError> {
        let id = thread_id(params)?;
        {
            let state = self.state();
            if let Some(watched) = state.threads.get(id) {
                return Ok(watched.view.turns());
            }
            if state.drafts.contains_key(id) {
                return Ok(vec![]);
            }
        }
        Ok(self.read_view(id).await?.turns())
    }

    async fn thread_read(&self, params: &Value) -> RpcResult {
        let view = self.read_view(thread_id(params)?).await?;
        let turns = if params["includeTurns"] == true {
            view.turns()
        } else {
            vec![]
        };
        let active = view.active_run().is_some();
        Ok(json!({"thread": translate::thread(&view.thread, &view.project_root, turns, active)}))
    }

    async fn thread_items(&self, params: &Value) -> RpcResult {
        let turns = self.turns(params).await?;
        let mut entries = turns
            .iter()
            .filter(|turn| params["turnId"].is_null() || turn["id"] == params["turnId"])
            .flat_map(|turn| {
                array(&turn["items"]).iter().map(|item| {
                    json!({
                        "turnId": turn["id"], "item": item,
                        "startedAtMs": item["startedAtMs"], "completedAtMs": item["completedAtMs"],
                    })
                })
            })
            .collect::<Vec<_>>();
        if params["sortDirection"] == "desc" {
            entries.reverse();
        }
        Ok(json!({"data": entries, "nextCursor": null, "backwardsCursor": null}))
    }

    async fn thread_fork(self: &Arc<Self>, params: &Value) -> RpcResult {
        let source = thread_id(params)?;
        let target = uuid::Uuid::new_v4().to_string();
        self.t3
            .dispatch(json!({
                "type": "thread.fork", "createdBy": "user", "creationSource": "web",
                "sourceThreadId": source, "targetThreadId": target,
                "sourcePoint": {"type": "latest_stable"},
                "sideChat": params["ephemeral"] == true,
            }))
            .await?;
        let resume = json!({"threadId": target, "excludeTurns": params["excludeTurns"]});
        self.thread_resume(&resume).await
    }

    /// Saves model and permission changes to T3 and returns the thread's model selection.
    async fn apply_settings(&self, params: &Value) -> Result<Value, RpcError> {
        let id = thread_id(params)?;
        let config = self.config().await?;
        let thread = {
            let mut state = self.state();
            if let Some(draft) = state.drafts.get_mut(id) {
                let selection = translate::select_model(&config, &draft["modelSelection"], params);
                draft["modelSelection"] = selection.clone();
                if let Some(mode) = RuntimeMode::from_params(params) {
                    draft["runtimeMode"] = json!(mode.as_str());
                }
                if let Some(mode) = interaction_mode(params) {
                    draft["interactionMode"] = json!(mode);
                }
                return Ok(selection);
            }
            state
                .threads
                .get(id)
                .map(|watched| watched.view.thread.clone())
                .ok_or_else(|| failed("open the thread before changing it"))?
        };
        if let Some(mode) = RuntimeMode::from_params(params)
            && thread["runtimeMode"] != mode.as_str()
        {
            let command = json!({"type": "thread.runtime-mode.set", "runtimeMode": mode.as_str()});
            self.thread_command(params, command).await?;
        }
        if let Some(mode) = interaction_mode(params)
            && thread["interactionMode"] != mode
        {
            let command = json!({"type": "thread.interaction-mode.set", "interactionMode": mode});
            self.thread_command(params, command).await?;
        }
        Ok(translate::select_model(
            &config,
            &thread["modelSelection"],
            params,
        ))
    }

    async fn turn_start(
        self: &Arc<Self>,
        request_id: &Value,
        params: &Value,
    ) -> Result<(), RpcError> {
        let id = thread_id(params)?.to_string();
        let text = translate::input_text(&params["input"]).map_err(failed)?;
        let selection = self.apply_settings(params).await?;
        let message = message_id(params);
        let attachments = self.attachments(&id, &message, &params["input"]).await?;
        self.state()
            .turn_starts
            .insert(message.clone(), request_id.clone());
        let sent = self
            .send_message(&id, &message, text, attachments, selection)
            .await;
        if let Err(error) = sent {
            let mut state = self.state();
            state.turn_starts.remove(&message);
            if let Some(watched) = state.threads.get_mut(&id) {
                watched.view.awaiting.remove(&message);
            }
            return Err(error);
        }
        let session = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(TURN_START_TIMEOUT).await;
            if let Some(request_id) = session.state().turn_starts.remove(&message) {
                let error = failed("T3 accepted the message but has not started the turn");
                session.respond(request_id, Err(error));
            }
        });
        Ok(())
    }

    async fn send_message(
        self: &Arc<Self>,
        id: &str,
        message: &str,
        text: String,
        attachments: Value,
        selection: Value,
    ) -> Result<(), RpcError> {
        let draft = self.state().drafts.get(id).cloned();
        let Some(draft) = draft else {
            let active = {
                let mut state = self.state();
                let watched = state
                    .threads
                    .get_mut(id)
                    .ok_or_else(|| failed("open the thread before sending to it"))?;
                watched.view.awaiting.insert(message.to_string());
                watched.view.active_run().is_some()
            };
            let mode = if active {
                "queue_after_active"
            } else {
                "start_immediately"
            };
            self.t3
                .dispatch(json!({
                    "type": "message.dispatch", "createdBy": "user", "creationSource": "web",
                    "threadId": id, "messageId": message, "text": text, "attachments": attachments,
                    "modelSelection": selection, "dispatchMode": {"type": mode},
                }))
                .await?;
            return Ok(());
        };
        let title = text.lines().next().unwrap_or_default();
        let title = title.chars().take(60).collect::<String>();
        let title = if title.trim().is_empty() {
            "New thread"
        } else {
            title.trim()
        };
        self.t3
            .call(
                "orchestration.launchThread",
                json!({
                    "commandId": uuid::Uuid::new_v4().to_string(), "creationSource": "web",
                    "threadId": id, "projectId": draft["projectId"],
                    "title": title, "generateTitle": true,
                    "modelSelection": selection, "runtimeMode": draft["runtimeMode"],
                    "interactionMode": draft["interactionMode"],
                    "workspaceStrategy": {"type": "root"},
                    "initialMessage": {"messageId": message, "text": text, "attachments": attachments},
                }),
            )
            .await?;
        self.state().drafts.remove(id);
        self.watch(id, /*announce_history*/ true).await?;
        Ok(())
    }

    /// Subscribes to a thread and returns once its first snapshot is loaded.
    async fn watch(self: &Arc<Self>, id: &str, announce_history: bool) -> anyhow::Result<()> {
        let shell = self.shell().await?;
        let (ready, loaded) = oneshot::channel();
        let session = self.clone();
        let thread_id = id.to_string();
        let task = tokio::spawn(async move {
            session
                .follow(&thread_id, &shell, announce_history, ready)
                .await;
        });
        let abort = task.abort_handle();
        let result = tokio::time::timeout(Duration::from_secs(30), loaded).await;
        match result {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => anyhow::bail!(error),
            Ok(Err(_)) | Err(_) => {
                abort.abort();
                anyhow::bail!("could not load the thread from T3");
            }
        }
        if let Some(watched) = self.state().threads.get_mut(id)
            && let Some(previous) = watched.task.replace(abort)
        {
            previous.abort();
        }
        Ok(())
    }

    async fn follow(
        self: Arc<Self>,
        id: &str,
        shell: &Value,
        announce_history: bool,
        ready: oneshot::Sender<Result<(), String>>,
    ) {
        let mut ready = Some(ready);
        loop {
            let mut stream = self
                .t3
                .subscribe("orchestration.subscribeThread", json!({"threadId": id}));
            while let Some(reply) = stream.next().await {
                let values = match reply {
                    Reply::Values(values) => values,
                    Reply::Done(result) => {
                        let error = result.err().unwrap_or_else(|| "the thread closed".into());
                        match ready.take() {
                            Some(ready) => {
                                let _ = ready.send(Err(error));
                            }
                            None => self.notify(
                                "warning",
                                json!({"threadId": id, "message": format!("T3 stopped updating this thread: {error}")}),
                            ),
                        }
                        return;
                    }
                };
                for value in values {
                    let outputs = if value["kind"] == "snapshot" {
                        let projection = &value["projection"];
                        match ready.take() {
                            Some(ready) => {
                                let mut view = ThreadView::default();
                                let project_id = &projection["thread"]["projectId"];
                                view.project_root = project_root(shell, project_id).to_string();
                                let outputs = if announce_history {
                                    view.awaiting =
                                        self.state().turn_starts.keys().cloned().collect();
                                    view.reconcile(projection)
                                } else {
                                    view.load(projection);
                                    vec![]
                                };
                                let previous = self
                                    .state()
                                    .threads
                                    .insert(id.to_string(), Watched { view, task: None });
                                if let Some(task) = previous.and_then(|watched| watched.task) {
                                    task.abort();
                                }
                                let _ = ready.send(Ok(()));
                                outputs
                            }
                            None => self.update(id, |view| view.reconcile(projection)),
                        }
                    } else if value["kind"] == "event" {
                        self.update(id, |view| view.apply(&value["event"]))
                    } else {
                        vec![]
                    };
                    self.emit(id, outputs);
                }
            }
            // The socket dropped. The client reconnects, and the new snapshot fills the gap.
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut ThreadView) -> Vec<Output>) -> Vec<Output> {
        match self.state().threads.get_mut(id) {
            Some(watched) => change(&mut watched.view),
            None => vec![],
        }
    }

    fn emit(&self, thread_id: &str, outputs: Vec<Output>) {
        for output in outputs {
            match output {
                Output::Notify(method, params) => self.notify(method, params),
                Output::TurnAccepted { message_id, turn } => {
                    let request_id = self.state().turn_starts.remove(&message_id);
                    if let Some(request_id) = request_id {
                        self.respond(request_id, Ok(json!({"turn": turn})));
                    }
                }
                Output::Ask {
                    t3_request_id,
                    method,
                    params,
                } => {
                    let id = format!("t3-{t3_request_id}");
                    self.state().asked.insert(
                        id.clone(),
                        Asked {
                            thread_id: thread_id.to_string(),
                            t3_request_id,
                            method,
                        },
                    );
                    self.send(json!({"id": id, "method": method, "params": params}));
                }
                Output::AskResolved { t3_request_id } => {
                    let id = format!("t3-{t3_request_id}");
                    self.state().asked.remove(&id);
                    self.notify(
                        "serverRequest/resolved",
                        json!({"threadId": thread_id, "requestId": id}),
                    );
                }
            }
        }
    }

    /// Handles the UI's reply to an approval or question.
    async fn answered(&self, message: Value) {
        let asked = message["id"]
            .as_str()
            .and_then(|id| self.state().asked.remove(id));
        let Some(asked) = asked else {
            return;
        };
        let mut command = json!({
            "type": "runtime-request.respond", "threadId": asked.thread_id,
            "requestId": asked.t3_request_id,
        });
        let result = &message["result"];
        if asked.method == "item/tool/requestUserInput" {
            if !result["answers"].is_object() {
                command["type"] = json!("thread.user-input.dismiss");
            } else {
                command["answers"] = user_answers(&result["answers"]);
            }
        } else {
            // Anything but a plain acceptance is refused.
            command["decision"] = json!(match result["decision"].as_str() {
                Some(decision @ ("accept" | "acceptForSession" | "cancel")) => decision,
                _ => "decline",
            });
        }
        if let Err(error) = self.t3.dispatch(command).await {
            self.notify(
                "warning",
                json!({
                    "threadId": asked.thread_id,
                    "message": format!("Your answer did not reach T3: {error:#}"),
                }),
            );
        }
    }
}

fn user_answers(answers: &Value) -> Value {
    let answers = answers.as_object().into_iter().flatten();
    let answers = answers.map(|(question, answer)| {
        let value = match array(&answer["answers"]) {
            [only] => only.clone(),
            many => json!(many),
        };
        (question.clone(), value)
    });
    Value::Object(answers.collect())
}

fn thread_id(params: &Value) -> Result<&str, RpcError> {
    params["threadId"]
        .as_str()
        .ok_or_else(|| failed("threadId is required"))
}

fn message_id(params: &Value) -> String {
    match params["clientUserMessageId"].as_str() {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => uuid::Uuid::new_v4().to_string(),
    }
}

fn interaction_mode(params: &Value) -> Option<&'static str> {
    match params["collaborationMode"]["mode"].as_str()? {
        "plan" => Some("plan"),
        _ => Some("default"),
    }
}

fn project_root<'a>(shell: &'a Value, project_id: &Value) -> &'a str {
    array(&shell["projects"])
        .iter()
        .find(|project| project["id"] == *project_id)
        .and_then(|project| project["workspaceRoot"].as_str())
        .unwrap_or("/")
}

/// Finds the project that contains `cwd`, preferring the deepest one.
fn choose_project<'a>(shell: &'a Value, cwd: Option<&str>) -> Result<&'a Value, RpcError> {
    let projects = array(&shell["projects"]);
    let cwd = cwd.unwrap_or_default();
    projects
        .iter()
        .filter(|project| {
            let root = project["workspaceRoot"].as_str().unwrap_or("\0");
            std::path::Path::new(cwd).starts_with(root)
        })
        .max_by_key(|project| project["workspaceRoot"].as_str().map(str::len))
        .ok_or_else(|| {
            let roots = projects
                .iter()
                .filter_map(|project| project["workspaceRoot"].as_str())
                .collect::<Vec<_>>();
            failed(format!(
                "`{cwd}` is not in a T3 project; projects: {}",
                roots.join(", ")
            ))
        })
}
