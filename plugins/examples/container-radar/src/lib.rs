use kiri_plugin_sdk::{Job, Tile, block, export_plugin, host};
use serde_json::{Map, Value, json};

fn handle(job: Job) -> Result<Value, String> {
    match job.kind.as_str() {
        "page" => handle_page(job),
        "tab" => handle_tab(job),
        "fact" => Ok(json!({
            "text": if job.target["state"] == "running" { "Monitored" } else { "Idle" },
            "tone": if job.target["state"] == "running" { "good" } else { "plain" }
        })),
        "column" => {
            let mut cells = Map::new();
            for row in &job.rows {
                if let Some(id) = row["id"].as_str() {
                    let running = row["state"] == "running";
                    cells.insert(
                        id.to_owned(),
                        json!({
                            "text": if running { "Tracked" } else { "Stopped" },
                            "tone": if running { "good" } else { "plain" }
                        }),
                    );
                }
            }
            Ok(json!({ "cells": cells }))
        }
        "action" => handle_action(job),
        "check" => handle_check(job),
        "command" => handle_command(job),
        "event" => {
            let containers = host::containers_list().unwrap_or_default();
            let running = containers.iter().filter(|c| c["state"] == "running").count();
            let _ = host::set_status(
                &format!("{running} running"),
                if running > 0 { "good" } else { "plain" },
                json!([{"text": format!("Event: {}", job.event), "tone": "info"}]),
                json!([{"label": "Open Radar", "go": "page:overview"}]),
            );
            let _ = host::set_counts(json!({ "overview": running }));
            Ok(json!({}))
        }
        _ => Ok(json!({})),
    }
}

fn handle_page(job: Job) -> Result<Value, String> {
    let containers = host::containers_list().unwrap_or_default();
    let running = containers.iter().filter(|c| c["state"] == "running").count();
    let total = containers.len();
    let _ = host::set_status(
        &format!("{running}/{total} running"),
        if running > 0 { "good" } else { "plain" },
        json!([{"text": format!("Tracking {total} containers"), "tone": "plain"}]),
        json!([{"label": "Open Radar", "go": "page:overview"}]),
    );
    let _ = host::set_counts(json!({ "overview": running, "rules": 1 }));

    if job.page == "rules" {
        let blocked = host::store_get("blocked_count").ok().and_then(|v| v.as_u64()).unwrap_or(0);
        let note = host::store_get("custom_note").ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        return Ok(json!({
            "subtitle": "Enforced before every docker pull",
            "blocks": [
                block::h("Pull Rules", Some("Powered by WebAssembly")),
                block::notice(
                    if job.settings["block_latest"].as_bool().unwrap_or(true) {
                        "Blocking :latest pulls is enabled."
                    } else {
                        "Blocking :latest pulls is disabled."
                    },
                    if job.settings["block_latest"].as_bool().unwrap_or(true) { "good" } else { "warning" },
                    Some(("Open settings", "settings")),
                ),
                block::facts(vec![
                    ("Blocked pulls", json!(blocked.to_string())),
                    ("Saved note", json!(if note.is_empty() { "None".to_owned() } else { note })),
                ]),
                block::form("save-note", vec![
                    json!({"key": "note", "label": "Policy note", "help": "Stored in plugin KV store", "type": "text", "value": ""})
                ], "Save note"),
            ]
        }));
    }

    let rows: Vec<Value> = containers
        .iter()
        .map(|c| {
            let state = c["state"].as_str().unwrap_or("unknown");
            json!({
                "key": c["id"],
                "cells": [
                    {"text": c["name"].as_str().unwrap_or(""), "sub": c["image"].as_str().unwrap_or("")},
                    {"badge": state, "tone": if state == "running" { "good" } else { "plain" }}
                ]
            })
        })
        .collect();

    Ok(json!({
        "count": running,
        "subtitle": "Live view from sandboxed WebAssembly",
        "blocks": [
            block::h("Container Radar", Some(&format!("{running} running of {total}"))),
            block::tiles(vec![
                Tile { k: "Running".into(), v: running.to_string(), sub: None, tone: Some("good".into()) },
                Tile { k: "Total".into(), v: total.to_string(), sub: None, tone: None },
            ]),
            block::table(&["Container", "State"], rows, &[1], Some("No containers found.")),
        ]
    }))
}

fn handle_tab(job: Job) -> Result<Value, String> {
    let name = job.target["name"].as_str().unwrap_or("container");
    let image = job.target["image"].as_str().unwrap_or("");
    Ok(json!({
        "blocks": [
            block::h("Radar Summary", Some(name)),
            block::facts(vec![
                ("Image", json!(image)),
                ("State", json!(job.target["state"].as_str().unwrap_or(""))),
            ]),
            block::buttons(vec![json!({"label": "Highlight in Radar", "go": "action:ping-note", "primary": true})]),
        ]
    }))
}

fn handle_action(job: Job) -> Result<Value, String> {
    if job.action == "save-note" {
        let note = job.values["note"].as_str().unwrap_or("");
        let _ = host::store_set("custom_note", json!(note));
        return Ok(json!({ "toast": { "text": "Saved policy note", "tone": "good" }, "refresh": true }));
    }
    let name = job.target["name"].as_str().unwrap_or("container");
    let _ = host::notify(&format!("Highlighted {name} in Radar"), "info", Some(("Open Radar", "page:overview")));
    Ok(json!({ "toast": { "text": format!("Radar highlighted {name}"), "tone": "good" } }))
}

fn handle_check(job: Job) -> Result<Value, String> {
    if job.hook == "before-pull" && job.settings["block_latest"].as_bool().unwrap_or(true) {
        let r = job.target_ref.as_str();
        if r.ends_with(":latest") || (!r.contains(':') && !r.contains('@')) {
            let n = host::store_get("blocked_count").ok().and_then(|v| v.as_u64()).unwrap_or(0);
            let _ = host::store_set("blocked_count", json!(n + 1));
            return Ok(json!({
                "answer": "block",
                "reason": format!("`{r}` uses :latest — pin an explicit version tag.")
            }));
        }
    }
    Ok(json!({ "answer": "allow" }))
}

fn handle_command(_job: Job) -> Result<Value, String> {
    let containers = host::containers_list().unwrap_or_default();
    let running = containers.iter().filter(|c| c["state"] == "running").count();
    Ok(json!({ "out": format!("container-radar: {running} running, {} total\n", containers.len()), "code": 0 }))
}

export_plugin!(handle);
