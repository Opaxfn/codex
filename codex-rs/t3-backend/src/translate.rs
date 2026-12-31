//! Pure conversions between T3 records and app-server protocol values.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use serde_json::json;

/// T3's limit on one image.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const EFFORT_OPTIONS: [&str; 2] = ["reasoningEffort", "effort"];

/// T3 permission modes, from least to most access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    pub fn parse(text: &str) -> Self {
        match text {
            "auto-accept-edits" => Self::AutoAcceptEdits,
            "auto" => Self::Auto,
            "full-access" => Self::FullAccess,
            _ => Self::ApprovalRequired,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    /// Reads the mode a client asked for, or `None` when it asked for nothing.
    ///
    /// Combinations T3 cannot express map to the mode with less access.
    pub fn from_params(params: &Value) -> Option<Self> {
        let sandbox = params["permissions"]
            .as_str()
            .or_else(|| params["sandboxPolicy"]["type"].as_str())
            .or_else(|| params["sandbox"].as_str())?;
        Some(match sandbox {
            ":danger-full-access" | "dangerFullAccess" | "danger-full-access" => {
                match params["approvalPolicy"].as_str() {
                    Some("never") => Self::FullAccess,
                    _ => Self::ApprovalRequired,
                }
            }
            ":workspace" | "workspaceWrite" | "workspace-write" => {
                match params["approvalsReviewer"].as_str() {
                    Some("auto_review" | "guardian_subagent") => Self::Auto,
                    _ => Self::AutoAcceptEdits,
                }
            }
            _ => Self::ApprovalRequired,
        })
    }

    /// Adds the matching permission fields to a thread response.
    fn describe(self, response: &mut Value) {
        let (approval, sandbox, profile) = match self {
            Self::FullAccess => (
                "never",
                json!({"type": "dangerFullAccess"}),
                ":danger-full-access",
            ),
            Self::Auto | Self::AutoAcceptEdits => (
                "on-request",
                json!({
                    "type": "workspaceWrite", "writableRoots": [], "networkAccess": true,
                    "excludeTmpdirEnvVar": false, "excludeSlashTmp": false,
                }),
                ":workspace",
            ),
            Self::ApprovalRequired => (
                "on-request",
                json!({"type": "readOnly", "networkAccess": false}),
                ":read-only",
            ),
        };
        response["approvalPolicy"] = json!(approval);
        response["approvalsReviewer"] = json!(if self == Self::Auto {
            "auto_review"
        } else {
            "user"
        });
        response["sandbox"] = sandbox;
        response["activePermissionProfile"] = json!({"id": profile, "extends": null});
    }
}

pub fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// Parses the UTC timestamps T3 emits (`2026-12-26T05:34:27.919Z`) to Unix milliseconds.
pub fn millis(value: &Value) -> Option<i64> {
    let text = value.as_str()?.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let mut time = time.splitn(3, ':');
    let hour = time.next()?.parse::<i64>().ok()?;
    let minute = time.next()?.parse::<i64>().ok()?;
    let second = time.next()?.parse::<f64>().ok()?;
    // Days since the epoch in the proleptic Gregorian calendar, with years starting in March.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some((days * 86_400 + hour * 3_600 + minute * 60) * 1_000 + (second * 1_000.0).round() as i64)
}

fn seconds(value: &Value) -> Option<i64> {
    millis(value).map(|ms| ms / 1_000)
}

fn model_id(selection: &Value) -> String {
    format!(
        "{}/{}",
        selection["instanceId"].as_str().unwrap_or("unknown"),
        selection["model"].as_str().unwrap_or("unknown")
    )
}

fn descriptor<'a>(model: &'a Value, ids: &[&str]) -> Option<&'a Value> {
    array(&model["capabilities"]["optionDescriptors"])
        .iter()
        .find(|option| option["type"] == "select" && ids.iter().any(|id| option["id"] == *id))
}

fn enabled_providers(config: &Value) -> impl Iterator<Item = &Value> {
    array(&config["providers"])
        .iter()
        .filter(|provider| provider["enabled"] == true)
}

fn find_model<'a>(config: &'a Value, id: &str) -> Option<(&'a Value, &'a Value)> {
    let qualified = id.split_once('/');
    enabled_providers(config)
        .flat_map(|provider| {
            array(&provider["models"])
                .iter()
                .map(move |model| (provider, model))
        })
        .find(|(provider, model)| match qualified {
            Some((instance, slug)) if provider["instanceId"] == instance => model["slug"] == slug,
            _ => model["slug"] == id,
        })
}

/// Lists every enabled provider's models. IDs are `<provider instance>/<model>`.
pub fn models(config: &Value) -> Vec<Value> {
    let default = default_selection(config).map(|selection| model_id(&selection));
    let mut models = Vec::new();
    for provider in enabled_providers(config) {
        let provider_name = provider["displayName"]
            .as_str()
            .or(provider["instanceId"].as_str())
            .unwrap_or("Provider");
        for model in array(&provider["models"]) {
            let id =
                model_id(&json!({"instanceId": provider["instanceId"], "model": model["slug"]}));
            let effort = descriptor(model, &EFFORT_OPTIONS);
            let options = effort.map(|e| array(&e["options"])).unwrap_or_default();
            let efforts = options
                .iter()
                .map(|o| json!({"reasoningEffort": o["id"], "description": o["description"].as_str().or(o["label"].as_str()).unwrap_or("")}))
                .collect::<Vec<_>>();
            let default_effort = options
                .iter()
                .find(|o| o["isDefault"] == true)
                .or(options.first())
                .map_or(json!("none"), |o| o["id"].clone());
            let tiers = descriptor(model, &["serviceTier"])
                .map(|tier| array(&tier["options"]))
                .unwrap_or_default()
                .iter()
                .filter(|tier| tier["id"] != "default")
                .map(|tier| json!({"id": tier["id"], "name": tier["label"], "description": tier["description"].as_str().unwrap_or("")}))
                .collect::<Vec<_>>();
            let description = match provider["status"].as_str() {
                Some("error") => format!(
                    "{provider_name} (T3 reports a problem: {})",
                    provider["message"].as_str().unwrap_or("unknown")
                ),
                _ => provider_name.to_string(),
            };
            let is_default = default.as_deref() == Some(id.as_str());
            models.push(json!({
                "id": id, "model": id, "upgrade": null, "upgradeInfo": null, "availabilityNux": null,
                "displayName": format!("{provider_name}: {}", model["name"].as_str().unwrap_or(&id)),
                "description": description, "modelSpecialty": null, "hidden": false,
                "supportedReasoningEfforts": efforts, "defaultReasoningEffort": default_effort,
                "inputModalities": ["text", "image"], "supportsPersonality": false, "multiAgentVersion": null,
                "additionalSpeedTiers": [], "serviceTiers": tiers, "defaultServiceTier": null,
                "availableAccessPrograms": null, "isDefault": is_default,
            }));
        }
    }
    models
}

/// The server's default model, else the first healthy provider's default.
pub fn default_selection(config: &Value) -> Option<Value> {
    let saved = &config["settings"]["defaultModelSelection"];
    if saved["model"].is_string() {
        return Some(saved.clone());
    }
    let ready = enabled_providers(config).filter(|p| p["status"] == "ready");
    ready.chain(enabled_providers(config)).find_map(|provider| {
        let models = array(&provider["models"]);
        let model = models
            .iter()
            .find(|m| m["isDefault"] == true)
            .or(models.first())?;
        Some(json!({"instanceId": provider["instanceId"], "model": model["slug"]}))
    })
}

/// Applies a client's model, effort and speed choices to `current`.
pub fn select_model(config: &Value, current: &Value, params: &Value) -> Value {
    let settings = &params["collaborationMode"]["settings"];
    let requested = settings["model"].as_str().or(params["model"].as_str());
    let Some((provider, model)) = requested
        .and_then(|id| find_model(config, id))
        .or_else(|| find_model(config, &model_id(current)))
    else {
        return current.clone();
    };
    let mut selection = json!({"instanceId": provider["instanceId"], "model": model["slug"]});
    let same_model =
        selection["instanceId"] == current["instanceId"] && selection["model"] == current["model"];
    let mut options = if same_model {
        array(&current["options"]).to_vec()
    } else {
        Vec::new()
    };
    let mut set = |ids: &[&str], value: Option<&str>| {
        let (Some(value), Some(option)) = (value, descriptor(model, ids)) else {
            return;
        };
        if array(&option["options"]).iter().any(|o| o["id"] == value) {
            options.retain(|o| o["id"] != option["id"]);
            options.push(json!({"id": option["id"], "value": value}));
        }
    };
    set(
        &EFFORT_OPTIONS,
        settings["reasoning_effort"]
            .as_str()
            .or(params["effort"].as_str()),
    );
    set(&["serviceTier"], params["serviceTier"].as_str());
    if !options.is_empty() {
        selection["options"] = json!(options);
    }
    selection
}

pub fn selected_option<'a>(selection: &'a Value, ids: &[&str]) -> &'a Value {
    array(&selection["options"])
        .iter()
        .find(|option| ids.iter().any(|id| option["id"] == *id))
        .map_or(&Value::Null, |option| &option["value"])
}

/// Converts a T3 thread, or a shell row describing one.
pub fn thread(thread: &Value, project_root: &str, turns: Vec<Value>, active: bool) -> Value {
    let created = seconds(&thread["createdAt"])
        .or_else(|| seconds(&thread["latestRunRequestedAt"]))
        .unwrap_or(0);
    let updated = seconds(&thread["latestRunCompletedAt"])
        .or_else(|| seconds(&thread["latestUserMessageAt"]))
        .or_else(|| seconds(&thread["updatedAt"]))
        .unwrap_or(created);
    let status = if active {
        json!({"type": "active", "activeFlags": []})
    } else {
        json!({"type": "idle"})
    };
    let branch = &thread["branch"];
    json!({
        "id": thread["id"], "sessionId": thread["id"],
        "forkedFromId": thread["forkedFrom"]["threadId"],
        "parentThreadId": thread["lineage"]["parentThreadId"],
        "preview": thread["title"], "name": thread["title"], "ephemeral": false,
        "section": null, "sectionEnteredAt": null, "projectId": null, "historyMode": "legacy",
        "modelProvider": thread["modelSelection"]["instanceId"].as_str().unwrap_or("t3"),
        "model": model_id(&thread["modelSelection"]),
        "reasoningEffort": selected_option(&thread["modelSelection"], &EFFORT_OPTIONS),
        "createdAt": created, "updatedAt": updated, "recencyAt": updated, "status": status,
        "path": null, "cwd": thread["worktreePath"].as_str().unwrap_or(project_root),
        "cliVersion": env!("CARGO_PKG_VERSION"), "originator": "t3", "source": "appServer",
        "threadSource": null, "agentNickname": null, "agentRole": null,
        "gitInfo": branch.is_string().then(|| json!({"sha": null, "branch": branch, "originUrl": null})),
        "turns": turns,
    })
}

/// Builds the shared response of `thread/start`, `thread/resume` and `thread/fork`.
pub fn thread_response(thread_value: Value, t3_thread: &Value) -> Value {
    let selection = &t3_thread["modelSelection"];
    let mode = RuntimeMode::parse(t3_thread["runtimeMode"].as_str().unwrap_or_default());
    let effort = selected_option(selection, &EFFORT_OPTIONS);
    let mut response = json!({
        "model": model_id(selection),
        "modelProvider": selection["instanceId"].as_str().unwrap_or("t3"),
        "serviceTier": selected_option(selection, &["serviceTier"]),
        "disabledPluginIds": [], "cwd": thread_value["cwd"],
        "runtimeWorkspaceRoots": [thread_value["cwd"]], "instructionSources": [],
        "reasoningEffort": effort,
        "collaborationMode": {
            "mode": if t3_thread["interactionMode"] == "plan" { "plan" } else { "default" },
            "settings": {
                "model": model_id(selection), "reasoning_effort": effort,
                "developer_instructions": null,
            },
        },
        "turnsBackwardsCursor": null, "itemsBackwardsCursor": null,
        "thread": thread_value,
    });
    mode.describe(&mut response);
    response
}

/// Maps a run status; `None` means the run is still waiting in T3's queue.
pub fn turn_status(run: &Value) -> Option<&'static str> {
    match run["status"].as_str().unwrap_or_default() {
        "queued" => None,
        "completed" => Some("completed"),
        "failed" => Some("failed"),
        "interrupted" | "cancelled" | "rolled_back" => Some("interrupted"),
        _ => Some("inProgress"),
    }
}

pub fn turn(run: &Value, items: Vec<Value>, error: Option<String>) -> Value {
    let started = millis(&run["startedAt"]).or_else(|| millis(&run["requestedAt"]));
    let completed = millis(&run["completedAt"]);
    json!({
        "id": run["id"], "clientTurnId": null, "rootTurnId": run["id"], "items": items,
        "itemsView": "full", "status": turn_status(run).unwrap_or("inProgress"),
        "error": error.map(|message| json!({
            "message": message, "codexErrorInfo": null, "additionalDetails": null, "misalignment": null,
        })),
        "startedAt": started.map(|ms| ms / 1_000), "completedAt": completed.map(|ms| ms / 1_000),
        "durationMs": started.zip(completed).map(|(start, end)| end - start),
    })
}

pub fn item_finished(item: &Value) -> bool {
    item["streaming"] != true
        && matches!(
            item["status"].as_str(),
            Some("completed" | "failed" | "cancelled" | "interrupted")
        )
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        value => serde_json::to_string_pretty(value).unwrap_or_default(),
    }
}

/// Converts one T3 turn item, or returns `None` for bookkeeping the UI does not draw.
pub fn item(source: &Value, cwd: &str) -> Option<Value> {
    let id = &source["id"];
    let finished = item_finished(source);
    let failed = source["status"] == "failed";
    let status = match (finished, failed) {
        (false, _) => "inProgress",
        (true, true) => "failed",
        (true, false) => "completed",
    };
    let duration = millis(&source["startedAt"])
        .zip(millis(&source["completedAt"]))
        .map(|(start, end)| end - start);
    // Notices have no app-server item of their own, so they appear as commentary.
    let message = |text: String, phase: Value| {
        json!({
            "type": "agentMessage", "id": id, "text": text, "phase": phase, "moderation": null,
            "memoryCitation": null, "delivery": null, "questions": null, "fileEnvironment": null,
        })
    };
    let notice = |text: String| Some(message(text, json!("commentary")));
    let mut converted = match source["type"].as_str()? {
        "user_message" => json!({
            "type": "userMessage", "id": id, "clientId": source["messageId"],
            "content": [{"type": "text", "text": source["text"], "text_elements": []}],
        }),
        "assistant_message" => {
            let phase = match source["phase"].as_str() {
                Some(phase @ ("commentary" | "final_answer")) => json!(phase),
                _ => Value::Null,
            };
            message(text_of(&source["text"]), phase)
        }
        "reasoning" => json!({
            "type": "reasoning", "id": id, "summary": [source["text"]], "content": [],
        }),
        "proposed_plan" => json!({"type": "plan", "id": id, "text": source["markdown"]}),
        "command_execution" => json!({
            "type": "commandExecution", "id": id, "pluginId": null, "scriptPath": null,
            "command": source["input"], "cwd": cwd, "processId": null, "source": "agent",
            "status": status, "commandActions": [], "aggregatedOutput": source["output"],
            "exitCode": source["exitCode"], "durationMs": duration,
        }),
        "file_change" => {
            let diff = source["diffStr"].as_str().unwrap_or_default();
            let change = |path: &Value, operation: Option<&str>, diff: &str| {
                let kind = match operation {
                    Some("create") => json!({"type": "add"}),
                    Some("delete") => json!({"type": "delete"}),
                    _ => json!({"type": "update", "move_path": null}),
                };
                json!({"path": path, "kind": kind, "diff": diff})
            };
            let changes = match array(&source["changes"]) {
                [] => vec![change(
                    &source["fileName"],
                    source["operation"].as_str(),
                    diff,
                )],
                [only] => vec![change(&only["path"], only["operation"].as_str(), diff)],
                many => many
                    .iter()
                    .map(|c| change(&c["path"], c["operation"].as_str(), ""))
                    .collect(),
            };
            json!({"type": "fileChange", "id": id, "changes": changes, "status": status})
        }
        "dynamic_tool" | "file_search" | "web_search" | "subagent" => {
            let (tool, arguments, output) = match source["type"].as_str()? {
                "file_search" => (
                    "file_search",
                    json!({"pattern": source["pattern"]}),
                    String::new(),
                ),
                "web_search" => (
                    "web_search",
                    json!({"queries": source["patterns"]}),
                    String::new(),
                ),
                "subagent" => (
                    "subagent",
                    json!({"prompt": source["prompt"]}),
                    text_of(&source["result"]),
                ),
                _ => (
                    source["toolName"].as_str().unwrap_or("tool"),
                    source["input"].clone(),
                    text_of(&source["output"]),
                ),
            };
            json!({
                "type": "dynamicToolCall", "id": id, "namespace": null, "tool": tool,
                "arguments": arguments, "status": status,
                "contentItems": (finished && !output.is_empty())
                    .then(|| json!([{"type": "inputText", "text": output}])),
                "success": finished.then_some(!failed), "durationMs": duration,
            })
        }
        "compaction" => json!({"type": "contextCompaction", "id": id}),
        "system_notice" | "notification" => {
            return notice(text_of(source.get("message").or(source.get("text"))?));
        }
        "handoff" => return notice(format!("Switched to {}.", text_of(&source["toModel"]))),
        "error" => return notice(format!("Error: {}", text_of(&source["failure"]["message"]))),
        "secret_request" | "link_request" | "feedback_request" | "handoff_request" => {
            return notice("The agent is asking for something only the T3 app can answer.".into());
        }
        _ => return None,
    };
    converted["startedAtMs"] = json!(millis(&source["startedAt"]));
    converted["completedAtMs"] = json!(finished.then(|| millis(&source["completedAt"])).flatten());
    Some(converted)
}

/// An image file as a data URL, the only form T3 accepts an upload in.
pub fn image_data_url(bytes: &[u8]) -> Result<String, String> {
    let mime = match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => return Err("only PNG, JPEG, GIF and WebP images can be sent".to_string()),
    };
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

/// The `assets.persistChatAttachments` entry for one image.
pub fn image_upload(data_url: &str, position: usize) -> Result<Value, String> {
    let (mime, data) = data_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .ok_or("only attached image files can be sent to T3, not image links")?;
    let size = STANDARD
        .decode(data)
        .map_err(|error| format!("image is not valid base64: {error}"))?
        .len();
    if size > MAX_IMAGE_BYTES {
        return Err("images must be 10 MiB or smaller".to_string());
    }
    let extension = mime.trim_start_matches("image/");
    Ok(json!({
        "type": "image", "name": format!("image-{position}.{extension}"),
        "mimeType": mime, "sizeBytes": size, "dataUrl": data_url,
    }))
}

/// Joins text input, and rejects kinds T3 would otherwise silently miss. Images are uploaded
/// separately.
pub fn input_text(input: &Value) -> Result<String, String> {
    let mut parts = Vec::new();
    let mut has_image = false;
    for part in array(input) {
        match part["type"].as_str() {
            Some("text") => parts.push(text_of(&part["text"])),
            Some("image" | "localImage") => has_image = true,
            Some("mention" | "skill") => {}
            kind => {
                return Err(format!(
                    "{} attachments are not supported with T3 yet",
                    kind.unwrap_or("these")
                ));
            }
        }
    }
    let text = parts.join("\n");
    if text.trim().is_empty() && !has_image {
        return Err("the message is empty".to_string());
    }
    Ok(text)
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
