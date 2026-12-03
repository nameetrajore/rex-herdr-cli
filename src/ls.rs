//! `rex-herdr-cli ls`: sessions, windows, layouts and blocks on one Rex server.

use crate::control::Control;
use crate::rex::Endpoint;
use anyhow::Result;
use serde_json::{Value, json};

pub async fn run(endpoint: &Endpoint, as_json: bool) -> Result<()> {
    let (rex, _events) = Control::connect(endpoint, "rex-herdr-cli ls").await?;
    let sessions = rex.call("session.list", json!({})).await?.payload;
    let mut out = Vec::new();

    for s in sessions["sessions"].as_array().into_iter().flatten() {
        let id = s["session_id"].as_str().unwrap_or_default();
        let view = rex
            .call("session.attach", json!({"session_id": id}))
            .await?
            .payload["view"]
            .clone();
        let blocks = rex
            .call("session.list_blocks", json!({"session_id": id}))
            .await?
            .payload["blocks"]
            .clone();
        let mut sizes = serde_json::Map::new();
        for b in blocks.as_array().into_iter().flatten() {
            let bid = b["block_id"].as_str().unwrap_or_default();
            if b["creator_name"] == "com.superlogical.terminal"
                && let Ok(size) = rex
                    .block_call("com.superlogical.terminal.size", id, bid, json!({}))
                    .await
            {
                sizes.insert(bid.to_owned(), size);
            }
        }
        rex.call("session.detach", json!({"session_id": id}))
            .await?;
        out.push(json!({"session": s, "view": view, "blocks": blocks, "sizes": sizes}));
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("server {endpoint}");
        for s in &out {
            print_session(s);
        }
    }
    Ok(())
}

fn short(id: &str) -> &str {
    // IDs are "kind:uuid"; the last 6 hex digits are what `rex ls` shows.
    &id[id.len().saturating_sub(6)..]
}

fn print_session(s: &Value) {
    let view = &s["view"];
    println!(
        "\n{}  ({})",
        s["session"]["label"].as_str().unwrap_or("?"),
        short(s["session"]["session_id"].as_str().unwrap_or(""))
    );
    let blocks: Vec<&Value> = s["blocks"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let describe = |bid: &str| -> String {
        let b = blocks.iter().find(|b| b["block_id"] == bid);
        let label = b.and_then(|b| b["label"].as_str()).unwrap_or("?");
        let kind = b
            .and_then(|b| b["creator_name"].as_str())
            .unwrap_or("?")
            .trim_start_matches("com.superlogical.");
        let size = &s["sizes"][bid];
        let size = if size.is_object() {
            format!(" {}×{}", size["columns"], size["rows"])
        } else {
            String::new()
        };
        let owner = size_owner(&s["sizes"][bid]);
        format!("{label} [{kind}{size}{owner}] {}", short(bid))
    };

    for (i, w) in view["windows"].as_array().into_iter().flatten().enumerate() {
        let active = if view["active_window_id"] == w["window_id"] {
            "  (active)"
        } else {
            ""
        };
        println!(
            "  {}. {}{active}",
            i + 1,
            w["label"].as_str().unwrap_or("?")
        );
        for layer in w["layers"].as_array().into_iter().flatten() {
            let floating = layer["kind"] != "tiled";
            if floating {
                let min = if layer["state"] == "minimized" {
                    ", minimized"
                } else {
                    ""
                };
                println!("     floating layer{min}:");
            }
            print_layout(
                &layer["layout"],
                if floating { 7 } else { 5 },
                &describe,
                &w["focused_block_id"],
                &w["zoomed_block_id"],
            );
        }
    }
    let detached: Vec<_> = blocks
        .iter()
        .filter(|b| b["placement"] != "placed")
        .collect();
    if !detached.is_empty() {
        println!("  detached:");
        for b in detached {
            println!("     {}", describe(b["block_id"].as_str().unwrap_or("")));
        }
    }
}

fn size_owner(size: &Value) -> String {
    match size["owner"].as_str() {
        Some(o) => format!(", owner {}", short(o)),
        None => String::new(),
    }
}

fn print_layout(
    node: &Value,
    indent: usize,
    describe: &dyn Fn(&str) -> String,
    focused: &Value,
    zoomed: &Value,
) {
    let pad = " ".repeat(indent);
    if let Some(bid) = node["block_id"].as_str() {
        let mut marks = String::new();
        if focused == bid {
            marks.push_str(" *focused");
        }
        if zoomed == bid {
            marks.push_str(" *zoomed");
        }
        println!("{pad}{}{marks}", describe(bid));
    } else if node["split"].is_object() {
        let sp = &node["split"];
        let dir = if sp["direction"] == "vertical" {
            "above/below"
        } else {
            "left/right"
        };
        println!(
            "{pad}split {dir} {:.0}%",
            sp["ratio"].as_f64().unwrap_or(0.5) * 100.0
        );
        print_layout(&sp["before"], indent + 2, describe, focused, zoomed);
        print_layout(&sp["after"], indent + 2, describe, focused, zoomed);
    } else if node.is_null() {
        println!("{pad}(empty)");
    }
}
