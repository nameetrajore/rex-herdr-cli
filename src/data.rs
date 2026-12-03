//! Rex data connections (`/api/data`): the binary HELLO / RESUME / WELCOME
//! handshake, then a byte stream. See Rex's llms.txt, "Data Connections".

use crate::control::{Control, DEAD_AFTER, PING_EVERY};
use crate::rex::{self, Endpoint, Ws};
use anyhow::{Context, Result, bail};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::time::{Instant, Interval};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub const TERMINAL: &str = "rex.data.terminal.v1";

#[derive(Clone, Copy, Debug)]
pub struct Welcome {
    pub token: [u8; 16],
    pub resume_window_ms: u32,
    pub nonce: u64,
}

pub struct DataConn {
    ws: Ws,
    pub welcome: Welcome,
    /// Keepalive, as on the control connection.
    ping: Interval,
    heard: Instant,
    /// When to drop the connection for a test (`REX_HERDR_TEST_DROP_EVERY`).
    test_drop_at: Option<Instant>,
}

/// Rex answered a HELLO or RESUME with REJECT, with this reason byte.
#[derive(Debug)]
pub struct Rejected(pub u8);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Rex refused the data connection: {}",
            reject_reason(self.0)
        )
    }
}
impl std::error::Error for Rejected {}

/// What ended a stream.
#[derive(Debug)]
pub enum End {
    /// Status 4000: the block closed. Don't reconnect.
    BlockClosed,
    /// Any other close or drop; `code` is None when the socket just dropped.
    Closed { code: Option<u16>, reason: String },
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            End::BlockClosed => write!(f, "block closed"),
            End::Closed { code: None, .. } => write!(f, "connection dropped"),
            End::Closed {
                code: Some(code),
                reason,
            } if reason.is_empty() => write!(f, "closed with status {code}"),
            End::Closed {
                code: Some(code),
                reason,
            } => write!(f, "closed with status {code}: {reason}"),
        }
    }
}

impl DataConn {
    /// Get a ticket over `control` (already attached to the session) and open
    /// a terminal stream.
    pub async fn open(
        endpoint: &Endpoint,
        control: &Control,
        session_id: &str,
        block_id: &str,
    ) -> Result<Self> {
        let ticket = control
            .call(
                "data.connect",
                json!({"session_id": session_id, "block_id": block_id, "data_ref_id": "terminal", "subprotocol": TERMINAL}),
            )
            .await?
            .payload["ticket"]
            .as_str()
            .context("data.connect returned no ticket")?
            .to_owned();
        let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(ticket.trim_end_matches('='))?;
        let mut hello = vec![0x01];
        hello.extend_from_slice(&ticket);
        Self::handshake(endpoint, hello).await
    }

    /// Continue a dropped stream from byte `received`.
    pub async fn resume(endpoint: &Endpoint, token: [u8; 16], received: u64) -> Result<Self> {
        let mut msg = vec![0x02];
        msg.extend_from_slice(&token);
        msg.extend_from_slice(&received.to_le_bytes());
        Self::handshake(endpoint, msg).await
    }

    /// Open the stream and send `first`, then wait for WELCOME, all within
    /// `HANDSHAKE_TIMEOUT`.
    async fn handshake(endpoint: &Endpoint, first: Vec<u8>) -> Result<Self> {
        tokio::time::timeout(rex::HANDSHAKE_TIMEOUT, Self::exchange(endpoint, first))
            .await
            .with_context(|| format!("Rex at {endpoint}: no data WELCOME in time"))?
    }

    async fn exchange(endpoint: &Endpoint, first: Vec<u8>) -> Result<Self> {
        let mut ws = endpoint.websocket("/api/data", TERMINAL).await?;
        rex::test_stall_handshake().await;
        ws.send(Message::binary(first)).await?;
        loop {
            match ws.next().await {
                Some(Ok(Message::Binary(b))) => {
                    let now = Instant::now();
                    return Ok(Self {
                        welcome: parse_welcome(&b)?,
                        ws,
                        ping: tokio::time::interval_at(now + PING_EVERY, PING_EVERY),
                        heard: now,
                        test_drop_at: rex::test_drop_every().map(|d| now + d),
                    });
                }
                Some(Ok(Message::Close(f))) => bail!("data handshake closed: {f:?}"),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e).context("data handshake"),
                None => bail!("data connection dropped during handshake"),
            }
        }
    }

    /// Next chunk of stream bytes, or how the stream ended. A connection
    /// that stays silent past `DEAD_AFTER`, even to pings, counts as dropped.
    pub async fn next(&mut self) -> Result<Vec<u8>, End> {
        let dropped = || End::Closed {
            code: None,
            reason: String::new(),
        };
        loop {
            let test_drop_at = self.test_drop_at;
            let test_drop = async move {
                match test_drop_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                frame = self.ws.next() => {
                    self.heard = Instant::now();
                    match frame {
                        Some(Ok(Message::Binary(b))) => return Ok(b.to_vec()),
                        Some(Ok(Message::Close(frame))) => return Err(end_of(frame)),
                        Some(Ok(_)) => continue, // pings are answered by tungstenite
                        Some(Err(_)) | None => return Err(dropped()),
                    }
                }
                _ = self.ping.tick() => {
                    let ping = Message::Ping(Vec::new().into());
                    if self.heard.elapsed() > DEAD_AFTER
                        || !matches!(tokio::time::timeout(DEAD_AFTER, self.ws.send(ping)).await, Ok(Ok(())))
                    {
                        return Err(dropped());
                    }
                }
                _ = test_drop => return Err(dropped()),
            }
        }
    }

    /// Close with 1000, which ends the stream on the server too.
    pub async fn finish(mut self) {
        let _ = self.ws.close(None).await;
    }
}

fn end_of(frame: Option<CloseFrame>) -> End {
    match frame {
        Some(f) if u16::from(f.code) == 4000 => End::BlockClosed,
        Some(f) => End::Closed {
            code: Some(f.code.into()),
            reason: f.reason.to_string(),
        },
        None => End::Closed {
            code: None,
            reason: String::new(),
        },
    }
}

fn parse_welcome(b: &[u8]) -> Result<Welcome> {
    match b.first() {
        Some(0x81) if b.len() == 32 => Ok(Welcome {
            token: b[1..17].try_into()?,
            resume_window_ms: u32::from_le_bytes(b[20..24].try_into()?),
            nonce: u64::from_le_bytes(b[24..32].try_into()?),
        }),
        Some(0x82) => Err(Rejected(b.get(1).copied().unwrap_or(0)).into()),
        _ => bail!("unexpected data handshake reply ({} bytes)", b.len()),
    }
}

fn reject_reason(r: u8) -> &'static str {
    match r {
        0x01 => "unknown, expired or used ticket",
        0x02 => "this client already streams this block",
        0x03 => "stream not available",
        0x04 => "limit reached",
        0x05 => "malformed or late handshake",
        0x06 => "server failure",
        0x07 => "wrong subprotocol for ticket",
        _ => "unknown reason",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_layout() {
        let mut b = vec![0x81];
        b.extend([7u8; 16]);
        b.extend([0, 0, 0]);
        b.extend(60_000u32.to_le_bytes());
        b.extend(42u64.to_le_bytes());
        let w = parse_welcome(&b).unwrap();
        assert_eq!(
            (w.token, w.resume_window_ms, w.nonce),
            ([7; 16], 60_000, 42)
        );
        assert!(
            parse_welcome(&[0x82, 0x03])
                .unwrap_err()
                .to_string()
                .contains("not available")
        );
    }
}
