use kiri_plugin_sdk::{Job, Tile, block, export_plugin, host};
use serde_json::{Value, json};

fn tunnels() -> Vec<Value> {
    match host::store_get("tunnels") {
        Ok(Value::Array(arr)) => arr,
        _ => vec![json!({"host": "shop-web.trycloudflare.com", "target": "localhost:8080", "status": "live"})],
    }
}

fn handle(job: Job) -> Result<Value, String> {
    let mut list = tunnels();
    match job.kind.as_str() {
        "page" => {
            let _ = host::set_status(
                &format!("{} tunnel{}", list.len(), if list.len() == 1 { "" } else { "s" }),
                "good",
                json!(list.iter().map(|t| json!({"text": format!("{} -> {}", t["host"].as_str().unwrap_or(""), t["target"].as_str().unwrap_or("")), "tone": "good"})).collect::<Vec<_>>()),
                json!([{"label": "Open in Share", "go": "view:share:cloudflare-tunnel"}]),
            );
            let _ = host::set_counts(json!({ "main": list.len() }));
            let rows: Vec<Value> = list.iter().map(|t| json!({
                "cells": [
                    {"text": t["host"].as_str().unwrap_or("")},
                    {"mono": t["target"].as_str().unwrap_or("")},
                    {"badge": t["status"].as_str().unwrap_or("live"), "tone": "good"}
                ]
            })).collect();
            Ok(json!({
                "count": list.len(),
                "subtitle": format!("Account {}", job.settings["account_id"].as_str().unwrap_or("demo")),
                "blocks": [
                    block::h("Cloudflare Tunnels", Some("Active public routes")),
                    block::tiles(vec![
                        Tile { k: "Active Tunnels".into(), v: list.len().to_string(), sub: None, tone: Some("good".into()) },
                    ]),
                    block::table(&["Hostname", "Local Target", "Status"], rows, &[2], Some("No tunnels yet. Share any running container with Cloudflare Tunnel from its menu.")),
                    block::buttons(vec![
                        json!({"label": "New tunnel…", "go": "action:new-tunnel-modal", "primary": true})
                    ]),
                ]
            }))
        }
        "action" => {
            if job.action == "new-tunnel-modal" {
                return Ok(json!({
                    "modal": {
                        "title": "New Cloudflare Tunnel",
                        "subtitle": "Expose a local port through Cloudflare",
                        "blocks": [
                            block::form("create-tunnel", vec![
                                json!({"key": "host", "label": "Subdomain", "help": "e.g. api.trycloudflare.com", "type": "text", "value": "preview.trycloudflare.com"}),
                                json!({"key": "target", "label": "Local target", "help": "Host and port", "type": "text", "value": "localhost:3000"})
                            ], "Create tunnel")
                        ]
                    }
                }));
            }
            if job.action == "create-tunnel" {
                let host_name = job.values["host"].as_str().unwrap_or("preview.trycloudflare.com");
                let target = job.values["target"].as_str().unwrap_or("localhost:3000");
                list.push(json!({"host": host_name, "target": target, "status": "live"}));
                let _ = host::store_set("tunnels", Value::Array(list));
                let _ = host::notify(&format!("Tunnel live: https://{host_name}"), "good", Some(("Open in Share", "view:share:cloudflare-tunnel")));
                return Ok(json!({ "toast": { "text": format!("Created tunnel {host_name}"), "tone": "good" }, "refresh": true }));
            }
            let name = job.target["name"].as_str().unwrap_or("service");
            let host_name = format!("{name}.trycloudflare.com");
            list.push(json!({"host": host_name, "target": format!("{name}:80"), "status": "live"}));
            let _ = host::store_set("tunnels", Value::Array(list));
            Ok(json!({ "toast": { "text": format!("Shared {name} at https://{host_name}"), "tone": "good" }, "open": "view:share:cloudflare-tunnel" }))
        }
        _ => Ok(json!({})),
    }
}

export_plugin!(handle);
