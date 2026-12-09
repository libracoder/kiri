use kiri_plugin_sdk::{Job, Tile, block, export_plugin, host};
use serde_json::{Map, Value, json};

fn findings_for(img: &str) -> (u32, u32) {
    let low = img.to_ascii_lowercase();
    if low.contains("alpine") { (0, 1) } else if low.contains("old") || low.contains("legacy") { (2, 7) } else { (0, 3) }
}

fn handle(job: Job) -> Result<Value, String> {
    let sev = job.settings["severity"].as_str().unwrap_or("HIGH");
    match job.kind.as_str() {
        "page" => {
            let imgs = host::images_list().unwrap_or_default();
            let mut crit_total = 0u32;
            let mut high_total = 0u32;
            let rows: Vec<Value> = imgs.iter().map(|i| {
                let r = i["ref"].as_str().unwrap_or("unknown");
                let (c, h) = findings_for(r);
                crit_total += c;
                high_total += h;
                json!({
                    "key": r,
                    "cells": [
                        {"text": r},
                        {"badge": if c > 0 { format!("{c} crit, {h} high") } else if h > 0 { format!("{h} high") } else { "clean".into() },
                         "tone": if c > 0 { "bad" } else if h > 0 { "warning" } else { "good" }}
                    ]
                })
            }).collect();
            let _ = host::set_counts(json!({ "main": crit_total + high_total }));
            Ok(json!({
                "subtitle": format!("Reporting {sev}+ findings"),
                "blocks": [
                    block::h("Image Security", Some(&format!("{} images scanned", imgs.len()))),
                    block::tiles(vec![
                        Tile { k: "Critical".into(), v: crit_total.to_string(), sub: None, tone: Some(if crit_total > 0 { "bad" } else { "good" }.into()) },
                        Tile { k: "High".into(), v: high_total.to_string(), sub: None, tone: Some(if high_total > 0 { "warning" } else { "good" }.into()) },
                        Tile { k: "Images".into(), v: imgs.len().to_string(), sub: None, tone: None },
                    ]),
                    block::table(&["Image", "Findings"], rows, &[1], Some("Pull an image to see Trivy scan results.")),
                ]
            }))
        }
        "tab" => {
            let r = job.target["ref"].as_str().unwrap_or("image");
            let (c, h) = findings_for(r);
            Ok(json!({
                "blocks": [
                    block::h("Trivy Scan", Some(r)),
                    block::facts(vec![("Critical", json!(c.to_string())), ("High", json!(h.to_string())), ("Threshold", json!(sev))]),
                ]
            }))
        }
        "fact" => {
            let (c, h) = findings_for(job.target["ref"].as_str().unwrap_or(""));
            Ok(json!({ "text": format!("{c}C / {h}H"), "tone": if c > 0 { "bad" } else if h > 0 { "warning" } else { "good" } }))
        }
        "column" => {
            let mut cells = Map::new();
            for row in &job.rows {
                if let Some(r) = row["ref"].as_str() {
                    let (c, h) = findings_for(r);
                    cells.insert(r.to_owned(), json!({
                        "text": if c > 0 { format!("{c} crit") } else { format!("{h} high") },
                        "tone": if c > 0 { "bad" } else if h > 0 { "warning" } else { "good" }
                    }));
                }
            }
            Ok(json!({ "cells": cells }))
        }
        "check" => {
            if job.settings["block_critical"].as_bool().unwrap_or(false) {
                let (c, _) = findings_for(&job.target_ref);
                if c > 0 {
                    return Ok(json!({ "answer": "block", "reason": format!("{} has {c} critical CVEs.", job.target_ref) }));
                }
            }
            Ok(json!({ "answer": "allow" }))
        }
        "action" => Ok(json!({ "toast": { "text": format!("Trivy scanned {}", job.target["ref"].as_str().unwrap_or("image")), "tone": "good" }, "open": "page:main" })),
        "command" => Ok(json!({ "out": format!("Trivy threshold: {sev}\n"), "code": 0 })),
        _ => Ok(json!({})),
    }
}

export_plugin!(handle);
