use kiri_plugin_sdk::{Job, Tile, block, export_plugin, host};
use serde_json::{Map, Value, json};

fn topics_list() -> Vec<(String, u64, u64)> {
    let mut base = vec![
        ("orders".to_owned(), 6, 12),
        ("payments".to_owned(), 3, 0),
        ("audit-log".to_owned(), 1, 2),
    ];
    if let Ok(Value::Array(extra)) = host::store_get("extra_topics") {
        for item in extra {
            if let Some(name) = item.as_str() {
                base.push((name.to_owned(), 3, 0));
            }
        }
    }
    base
}

fn handle(job: Job) -> Result<Value, String> {
    let broker = job.settings["broker"].as_str().unwrap_or("localhost:9092");
    let topics = topics_list();
    let total_lag: u64 = topics.iter().map(|t| t.2).sum();
    match job.kind.as_str() {
        "page" => {
            let _ = host::set_status(
                &format!("{total_lag} lagging"),
                if total_lag > 0 { "warning" } else { "good" },
                json!([{"text": format!("Broker: {broker}"), "tone": "plain"}, {"text": format!("{} topics active", topics.len()), "tone": "good"}]),
                json!([{"label": "Open Kafka", "go": "page:main"}]),
            );
            let _ = host::set_counts(json!({ "main": topics.len() }));
            let rows: Vec<Value> = topics.iter().map(|(n, parts, lag)| json!({
                "key": n,
                "cells": [
                    {"text": n, "sub": format!("{parts} partitions")},
                    {"badge": if *lag > 0 { format!("{lag} lag") } else { "caught up".into() }, "tone": if *lag > 0 { "warning" } else { "good" }}
                ]
            })).collect();
            Ok(json!({
                "count": topics.len(),
                "subtitle": format!("Broker {broker}"),
                "blocks": [
                    block::h("Kafka Topics", Some(&format!("{} topics", topics.len()))),
                    block::tiles(vec![
                        Tile { k: "Topics".into(), v: topics.len().to_string(), sub: None, tone: Some("good".into()) },
                        Tile { k: "Total Lag".into(), v: total_lag.to_string(), sub: Some("across consumer groups".into()), tone: Some(if total_lag > 0 { "warning" } else { "good" }.into()) },
                    ]),
                    block::table(&["Topic", "Consumer Lag"], rows, &[1], Some("No topics.")),
                    block::h("Create topic", None),
                    block::form("create-topic", vec![
                        json!({"key": "name", "label": "Topic name", "help": "Added immediately to the topic list", "type": "text", "value": ""})
                    ], "Create topic"),
                ]
            }))
        }
        "tab" => Ok(json!({
            "blocks": [
                block::h("Kafka Topics", Some(broker)),
                block::table(
                    &["Topic", "Lag"],
                    topics.iter().map(|(n, _, lag)| json!({"cells": [n, {"badge": lag.to_string(), "tone": if *lag > 0 { "warning" } else { "good" }}]})).collect(),
                    &[1],
                    None,
                ),
            ]
        })),
        "fact" => Ok(json!({ "text": format!("{total_lag} lagging"), "tone": if total_lag > 0 { "warning" } else { "good" } })),
        "column" => {
            let mut cells = Map::new();
            for row in &job.rows {
                if let (Some(id), Some(img)) = (row["id"].as_str(), row["image"].as_str()) {
                    if img.to_ascii_lowercase().contains("kafka") {
                        cells.insert(id.to_owned(), json!({ "text": format!("{total_lag} lag"), "tone": "warning" }));
                    }
                }
            }
            Ok(json!({ "cells": cells }))
        }
        "action" => {
            if job.action == "create-topic" {
                let name = job.values["name"].as_str().unwrap_or("").trim();
                if name.is_empty() {
                    return Err("Topic name is required".into());
                }
                let mut extra = match host::store_get("extra_topics") {
                    Ok(Value::Array(a)) => a,
                    _ => Vec::new(),
                };
                extra.push(json!(name));
                let _ = host::store_set("extra_topics", Value::Array(extra));
                return Ok(json!({ "toast": { "text": format!("Created topic `{name}`"), "tone": "good" }, "refresh": true }));
            }
            Ok(json!({ "toast": { "text": format!("Consumer lag: {total_lag} messages"), "tone": "warning" }, "open": "page:main" }))
        }
        "command" => {
            let out = topics.iter().map(|(n, p, l)| format!("{n}\t{p} partitions\tlag={l}\n")).collect::<String>();
            Ok(json!({ "out": out, "code": 0 }))
        }
        _ => Ok(json!({})),
    }
}

export_plugin!(handle);
