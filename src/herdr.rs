//! Talking to a Herdr server: newline-delimited JSON over its Unix socket,
//! the same API `herdr api schema` describes.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    /// The socket of a named Herdr session (`default` is the unnamed one).
    pub fn session(name: &str) -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME not set")?);
        let dir = home.join(".config/herdr");
        let socket = if name == "default" {
            dir.join("herdr.sock")
        } else {
            dir.join("sessions").join(name).join("herdr.sock")
        };
        if !socket.exists() {
            bail!(
                "Herdr session {name:?} isn't running (no {})",
                socket.display()
            );
        }
        Ok(Self { socket })
    }

    /// The server at `socket`, such as `$HERDR_SOCKET_PATH`.
    pub fn at(socket: PathBuf) -> Self {
        Self { socket }
    }

    /// Call `method` and return its `result`.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let req = json!({"id": "rex-herdr-cli", "method": method, "params": params});
        let exchange = async {
            let mut sock = UnixStream::connect(&self.socket).await?;
            sock.write_all(format!("{req}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(sock).read_line(&mut line).await?;
            std::io::Result::Ok(line)
        };
        let line = tokio::time::timeout(Duration::from_secs(10), exchange)
            .await
            .with_context(|| format!("Herdr {method} timed out"))?
            .with_context(|| format!("Herdr {method}"))?;
        let resp: Value = serde_json::from_str(&line)
            .with_context(|| format!("Herdr {method}: bad reply {line:?}"))?;
        if let Some(err) = resp.get("error") {
            bail!(HerdrError {
                method: method.to_owned(),
                code: err["code"].as_str().unwrap_or("?").to_owned(),
                message: err["message"].as_str().unwrap_or_default().to_owned(),
            });
        }
        Ok(resp["result"].clone())
    }

    /// Subscribe to Herdr events (`events.subscribe`; `types` such as
    /// `pane.closed`). Each event arrives as `{"event": kind, "data": {…}}`.
    /// The receiver ends when the connection does, such as when the Herdr
    /// server stops; Herdr sends no events for that.
    pub async fn subscribe(&self, types: &[&str]) -> Result<mpsc::UnboundedReceiver<Value>> {
        let subs: Vec<Value> = types.iter().map(|t| json!({"type": t})).collect();
        let req = json!({"id": "rex-herdr-cli", "method": "events.subscribe", "params": {"subscriptions": subs}});
        let mut sock = UnixStream::connect(&self.socket)
            .await
            .context("Herdr events.subscribe")?;
        sock.write_all(format!("{req}\n").as_bytes()).await?;
        let mut lines = BufReader::new(sock).lines();
        let first = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .context("Herdr events.subscribe timed out")??
            .context("Herdr closed the subscription")?;
        let resp: Value = serde_json::from_str(&first)?;
        if resp["result"]["type"] != "subscription_started" {
            bail!("Herdr events.subscribe: unexpected reply {first}");
        }
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && v["event"].is_string()
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

#[derive(Debug)]
pub struct HerdrError {
    pub method: String,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for HerdrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Herdr {} failed: {} ({})",
            self.method, self.message, self.code
        )
    }
}
impl std::error::Error for HerdrError {}

const SOURCE: &str = "rex-herdr-cli";

/// The pane `attach` runs in, for reporting its agent (src/agent.rs).
pub struct Pane {
    client: Client,
    pane_id: String,
    seq: u64,
}

impl Pane {
    /// The pane we run in, if we run inside Herdr.
    pub fn current() -> Option<Self> {
        if std::env::var("HERDR_ENV").ok()? != "1" {
            return None;
        }
        let seq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        Some(Self {
            client: Client {
                socket: std::env::var_os("HERDR_SOCKET_PATH")?.into(),
            },
            pane_id: std::env::var("HERDR_PANE_ID").ok()?,
            seq,
        })
    }

    /// Report `agent` as `state` (idle, working, blocked or unknown).
    pub async fn report(&mut self, agent: &str, state: &str, message: Option<&str>) {
        self.seq += 1;
        let mut params = json!({"pane_id": self.pane_id, "source": SOURCE, "agent": agent, "state": state, "seq": self.seq});
        if let Some(m) = message {
            params["message"] = json!(m);
        }
        // Best effort: agent status is cosmetic.
        let _ = self.client.call("pane.report_agent", params).await;
    }

    /// Stop reporting `agent` for this pane. Needs a `seq` above the last
    /// report's: without one, Herdr treats the release as stale and ignores it.
    pub async fn release(&mut self, agent: &str) {
        self.seq += 1;
        let params =
            json!({"pane_id": self.pane_id, "source": SOURCE, "agent": agent, "seq": self.seq});
        let _ = self.client.call("pane.release_agent", params).await;
    }

    /// Herdr's agent detection manifests: `{"manifests": [{"agent", "source"}]}`.
    pub async fn agent_manifests(&self) -> Result<Value> {
        self.client.call("server.agent_manifests", json!({})).await
    }

    /// What Herdr's screen rules say about the agent reported for this pane.
    pub async fn explain(&self) -> Option<Value> {
        let r = self
            .client
            .call("agent.explain", json!({"target": self.pane_id}))
            .await;
        r.ok().map(|r| r["explain"].clone())
    }
}
