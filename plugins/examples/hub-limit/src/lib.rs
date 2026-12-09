use kiri_plugin_sdk::{Job, export_plugin, host};
use serde_json::{Value, json};

fn update_status(remaining: i64, warn_below: i64) {
    let tone = if remaining <= 0 { "bad" } else if remaining <= warn_below { "warning" } else { "good" };
    let _ = host::set_status(
        &format!("Hub {remaining}/100"),
        tone,
        json!([
            {"text": format!("{remaining} anonymous pulls remaining this window"), "tone": tone},
            {"text": format!("Warning threshold: {warn_below} pulls"), "tone": "plain"}
        ]),
        json!([{"label": "Settings", "go": "settings"}]),
    );
}

fn handle(job: Job) -> Result<Value, String> {
    let warn_below = job.settings["warn_below"].as_i64().unwrap_or(20);
    let mut rem = host::store_get("remaining").ok().and_then(|v| v.as_i64()).unwrap_or(87);
    match job.kind.as_str() {
        "event" if job.event == "image.pulled" => {
            rem = (rem - 1).max(0);
            let _ = host::store_set("remaining", json!(rem));
            update_status(rem, warn_below);
            if rem <= warn_below {
                let _ = host::notify(&format!("Docker Hub pull quota low: {rem}/100 left"), "warning", Some(("Settings", "settings")));
            }
            Ok(json!({}))
        }
        "command" => {
            update_status(rem, warn_below);
            Ok(json!({ "out": format!("Docker Hub quota: {rem}/100 remaining\n"), "code": 0 }))
        }
        _ => {
            update_status(rem, warn_below);
            Ok(json!({}))
        }
    }
}

export_plugin!(handle);
