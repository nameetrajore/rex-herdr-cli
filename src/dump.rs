//! `rex-herdr-cli dump`: record a block's raw stream for a few seconds and report
//! how it splits (issue 005). Read-only: it never resizes or takes ownership.

use crate::control::Control;
use crate::data::DataConn;
use crate::rex::Endpoint;
use crate::stream::{Item, Splitter};
use crate::target;
use anyhow::Result;
use std::time::Duration;

/// With `test_resume`, the data connection is dropped (no close frame) after
/// one second and resumed from the bytes received, as `attach` does after a
/// network drop (issue 010).
pub async fn run(
    endpoint: &Endpoint,
    session: &str,
    block: &str,
    secs: u64,
    out: Option<&str>,
    test_resume: bool,
) -> Result<()> {
    let (rex, _events) = Control::connect(endpoint, "rex-herdr-cli dump").await?;
    let t = target::resolve(&rex, session, block).await?;
    let mut conn = DataConn::open(endpoint, &rex, &t.session_id, &t.block_id).await?;
    let w = conn.welcome;
    println!(
        "block {} in {}: nonce {}, resume window {} ms",
        t.block_id, t.session_id, w.nonce, w.resume_window_ms
    );

    let mut raw = Vec::new();
    let mut splitter = Splitter::new(w.nonce);
    let (mut snapshot, mut output) = (0usize, 0usize);
    let deadline = tokio::time::sleep(Duration::from_secs(secs));
    tokio::pin!(deadline);
    let drop_at = tokio::time::sleep(Duration::from_secs(if test_resume { 1 } else { secs + 1 }));
    tokio::pin!(drop_at);
    let mut dropped = false;
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            _ = &mut drop_at, if test_resume && !dropped => {
                dropped = true;
                let token = conn.welcome.token;
                drop(conn); // no close frame: Rex keeps the stream for a resume
                tokio::time::sleep(Duration::from_millis(1500)).await;
                conn = DataConn::resume(endpoint, token, raw.len() as u64).await?;
                println!("  dropped and resumed at byte {} (nonce {} unchanged: {})",
                    raw.len(), conn.welcome.nonce, conn.welcome.nonce == w.nonce);
            }
            chunk = conn.next() => match chunk {
                Ok(bytes) => {
                    raw.extend_from_slice(&bytes);
                    for item in splitter.feed(&bytes) {
                        match item {
                            Item::Snapshot(b) => snapshot += b.len(),
                            Item::Output(b) => output += b.len(),
                            Item::Rex(v) => println!("  at byte {:>8}: rex {v}", snapshot + output),
                        }
                    }
                }
                Err(end) => { println!("stream ended: {end:?}"); break; }
            }
        }
    }
    // Closing with 1000 ends this client's stream; it never had ownership.
    conn.finish().await;

    let magic = String::from_utf8_lossy(&raw[..raw.len().min(8)]).to_string();
    println!(
        "{} bytes: snapshot {snapshot} (starts {magic:?}), program output {output}",
        raw.len()
    );
    if let Some(path) = out {
        std::fs::write(path, &raw)?;
        println!("raw stream written to {path}");
    }
    Ok(())
}
