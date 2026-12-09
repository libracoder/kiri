use kiri_plugin_sdk::{Job, Tile, block, export_plugin, host};
use serde_json::{Value, json};

fn apps() -> Vec<Value> {
    match host::store_get("apps") {
        Ok(Value::Array(arr)) => arr,
        _ => vec![
            json!({"name": "shop-api", "env": "production", "status": "healthy"}),
            json!({"name": "docs-site", "env": "staging", "status": "healthy"}),
        ],
    }
}

fn handle(job: Job) -> Result<Value, String> {
    let url = job.settings["server_url"].as_str().unwrap_or("https://coolify.local");
    let mut list = apps();
    match job.kind.as_str() {
        "page" => {
            let _ = host::set_counts(json!({ "apps": list.len(), "servers": 1 }));
            if job.page == "servers" {
                return Ok(json!({
                    "subtitle": url,
                    "blocks": [
                        block::h("Coolify Servers", Some("1 connected")),
                        block::table(&["Server", "Address", "Status"], vec![
                            json!({"cells": [{"text": "prod-eu-1"}, {"mono": url}, {"badge": "reachable", "tone": "good"}]})
                        ], &[2], None),
                    ]
                }));
            }
            let rows: Vec<Value> = list.iter().map(|a| json!({
                "cells": [
                    {"text": a["name"].as_str().unwrap_or("")},
                    a["env"].as_str().unwrap_or("production"),
                    {"badge": a["status"].as_str().unwrap_or("healthy"), "tone": "good"}
                ]
            })).collect();
            Ok(json!({
                "count": list.len(),
                "subtitle": format!("Connected to {url}"),
                "blocks": [
                    block::h("Coolify Apps", Some(&format!("{} deployed", list.len()))),
                    block::tiles(vec![
                        Tile { k: "Apps".into(), v: list.len().to_string(), sub: None, tone: Some("good".into()) },
                        Tile { k: "Servers".into(), v: "1".into(), sub: Some("prod-eu-1".into()), tone: None },
                    ]),
                    block::table(&["App", "Environment", "Status"], rows, &[2], Some("No apps deployed yet.")),
                ]
            }))
        }
        "tab" => {
            let proj = job.target["name"].as_str().unwrap_or("project");
            Ok(json!({
                "blocks": [
                    block::h("Coolify Deployments", Some(proj)),
                    block::notice(&format!("Ready to deploy `{proj}` to {url}"), "info", Some(("Deploy now", "action:deploy:coolify"))),
                ]
            }))
        }
        "fact" => Ok(json!({ "text": "Connected to Coolify", "tone": "good" })),
        "action" => {
            let proj = job.target["name"].as_str().unwrap_or("new-app");
            list.push(json!({"name": proj, "env": "production", "status": "deployed"}));
            let _ = host::store_set("apps", Value::Array(list));
            let _ = host::notify(&format!("Deployed `{proj}` to Coolify"), "good", Some(("Open Apps", "page:apps")));
            Ok(json!({ "toast": { "text": format!("Deployed `{proj}` to Coolify"), "tone": "good" }, "open": "page:apps" }))
        }
        "command" => Ok(json!({ "out": format!("{} Coolify apps on {url}\n", list.len()), "code": 0 })),
        _ => Ok(json!({})),
    }
}

export_plugin!(handle);
