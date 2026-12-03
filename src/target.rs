//! Turning what a person types (a label, a short ID or a full ID) into Rex
//! session and block IDs, and attaching the control connection.

use crate::control::Control;
use anyhow::{Result, bail};
use serde_json::{Value, json};

#[derive(Clone)]
pub struct Target {
    pub session_id: String,
    pub block_id: String,
}

fn matches(item: &Value, id_key: &str, wanted: &str) -> bool {
    let id = item[id_key].as_str().unwrap_or_default();
    id == wanted || item["label"] == wanted || (wanted.len() >= 6 && id.ends_with(wanted))
}

fn pick<'a>(items: &'a [Value], id_key: &str, wanted: &str, what: &str) -> Result<&'a Value> {
    let found: Vec<_> = items
        .iter()
        .filter(|i| matches(i, id_key, wanted))
        .collect();
    match found.as_slice() {
        [one] => Ok(one),
        [] => bail!("no {what} matches {wanted:?}"),
        _ => bail!("{wanted:?} matches {} {what}s; use an ID", found.len()),
    }
}

/// Resolve and attach to the session. Leaves `rex` attached.
pub async fn resolve(rex: &Control, session: &str, block: &str) -> Result<Target> {
    let sessions = rex.call("session.list", json!({})).await?.payload["sessions"].clone();
    let sessions = sessions.as_array().cloned().unwrap_or_default();
    let session_id = pick(&sessions, "session_id", session, "session")?["session_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    rex.call("session.attach", json!({"session_id": session_id}))
        .await?;
    let blocks = rex
        .call("session.list_blocks", json!({"session_id": session_id}))
        .await?
        .payload["blocks"]
        .clone();
    let blocks = blocks.as_array().cloned().unwrap_or_default();
    let block = pick(&blocks, "block_id", block, "block")?;
    if block["creator_name"] != "com.superlogical.terminal" {
        bail!("block is a {}, not a terminal", block["creator_name"]);
    }
    Ok(Target {
        session_id,
        block_id: block["block_id"].as_str().unwrap_or_default().to_owned(),
    })
}
