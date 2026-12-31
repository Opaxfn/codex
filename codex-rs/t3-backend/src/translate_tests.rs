use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn config() -> Value {
    let effort = |id: &str| {
        json!([{"id": id, "type": "select", "options": [
            {"id": "low", "label": "Low"}, {"id": "high", "label": "High", "isDefault": true},
        ]}])
    };
    json!({"settings": {"defaultModelSelection": null}, "providers": [
        {"instanceId": "codex", "displayName": "Codex", "enabled": true, "status": "error", "message": "probe failed",
         "models": [{"slug": "gpt", "name": "GPT", "isDefault": true, "capabilities": {"optionDescriptors": effort("reasoningEffort")}}]},
        {"instanceId": "claudeAgent", "displayName": "Claude", "enabled": true, "status": "ready",
         "models": [{"slug": "opus", "name": "Opus", "isDefault": true, "capabilities": {"optionDescriptors": effort("effort")}}]},
        {"instanceId": "off", "enabled": false, "models": [{"slug": "hidden", "name": "Hidden"}]},
    ]})
}

#[test]
fn models_match_the_app_server_schema_and_name_their_provider() {
    let models = models(&config());
    for model in &models {
        serde_json::from_value::<codex_app_server_protocol::Model>(model.clone()).unwrap();
    }
    let ids = models
        .iter()
        .map(|m| (m["id"].clone(), m["isDefault"].clone()));
    assert_eq!(
        ids.collect::<Vec<_>>(),
        vec![
            (json!("codex/gpt"), json!(false)),
            // A healthy provider wins over a broken one.
            (json!("claudeAgent/opus"), json!(true)),
        ]
    );
}

#[test]
fn switching_provider_uses_that_provider_s_option_names() {
    let current = json!({"instanceId": "codex", "model": "gpt", "options": [{"id": "reasoningEffort", "value": "low"}]});
    let selected = select_model(
        &config(),
        &current,
        &json!({"model": "claudeAgent/opus", "effort": "high"}),
    );
    assert_eq!(
        selected,
        json!({"instanceId": "claudeAgent", "model": "opus", "options": [{"id": "effort", "value": "high"}]})
    );
    // Unknown models keep the thread's own selection.
    assert_eq!(
        select_model(&config(), &current, &json!({"model": "nope"})),
        current
    );
}

#[test]
fn permissions_never_widen_when_t3_has_no_equivalent() {
    let mode = |params: Value| RuntimeMode::from_params(&params);
    assert_eq!(mode(json!({"approvalPolicy": "never"})), None);
    assert_eq!(
        mode(
            json!({"sandboxPolicy": {"type": "dangerFullAccess"}, "approvalPolicy": "on-request"})
        ),
        Some(RuntimeMode::ApprovalRequired)
    );
    assert_eq!(
        mode(json!({"permissions": ":danger-full-access", "approvalPolicy": "never"})),
        Some(RuntimeMode::FullAccess)
    );
    assert_eq!(
        mode(json!({"permissions": "my-profile", "approvalPolicy": "never"})),
        Some(RuntimeMode::ApprovalRequired)
    );
}

#[test]
fn timestamps_convert_to_unix_milliseconds() {
    assert_eq!(millis(&json!("1970-01-01T00:00:00.000Z")), Some(0));
    assert_eq!(
        millis(&json!("2024-02-29T12:00:00.250Z")),
        Some(1_709_208_000_250)
    );
    assert_eq!(millis(&json!("yesterday")), None);
}

#[test]
fn images_are_uploaded_and_other_attachments_are_refused() {
    assert_eq!(
        input_text(&json!([{"type": "localImage", "path": "/a.png"}])),
        Ok(String::new())
    );
    assert!(input_text(&json!([{"type": "localAudio", "path": "/a.wav"}])).is_err());

    let url = image_data_url(b"\x89PNG\r\n").expect("png");
    assert_eq!(
        image_upload(&url, 1),
        Ok(json!({
            "type": "image", "name": "image-1.png", "mimeType": "image/png",
            "sizeBytes": 6, "dataUrl": url,
        }))
    );
    assert!(image_data_url(b"plain text").is_err());
    assert!(image_upload("https://example.com/a.png", 1).is_err());
}
