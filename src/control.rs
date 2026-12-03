//! Rex control connection (`rex.control.v1`): JSON requests, responses and
//! events over one WebSocket. See docs/SPEC.md §10 and Rex's llms.txt,
//! "The Control Connection" and "Reconnecting".

use crate::rex::{self, API_MIN_REVISION, API_REVISION, Endpoint, Ws};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

/// A failed request, as Rex reports it. Branch on `code` (Rex docs, "Errors").
#[derive(Debug)]
pub struct RexError {
    pub method: String,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for RexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} failed: {} ({})",
            self.method, self.message, self.code
        )
    }
}
impl std::error::Error for RexError {}

/// A successful response: its `seq` (apply events with a higher seq on top
/// of the payload) and the payload.
pub struct Reply {
    pub seq: u64,
    pub payload: Value,
}

/// What a control connection passes on, in order.
#[derive(Debug)]
pub enum Incoming {
    /// A Rex `event` message.
    Event(Value),
    /// The connection dropped and is being reopened (`connect_lasting`
    /// only). Calls made meanwhile wait for it, up to `CALL_TIMEOUT`.
    Lost,
    /// Connected again. Events sent while away are lost: read the state
    /// again. `resumed` false means Rex didn't keep this client (away over
    /// 60 s, or the server restarted): it has a new ID and is attached to
    /// nothing.
    Reconnected { resumed: bool },
}

/// Give up on a request after this long, so a stuck Rex can't freeze us.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Ping Rex this often. Rex pings only every 120 s; a connection that died
/// without a FIN (a laptop changing networks) would go unnoticed that long.
pub const PING_EVERY: Duration = Duration::from_secs(15);
/// Take the connection for dead after hearing nothing for this long.
pub const DEAD_AFTER: Duration = Duration::from_secs(40);

/// Requests waiting for their response. `closed` is set, under the same lock,
/// when the connection ends for good, so a request can't be added after the
/// connection task has failed all the others and then wait forever.
#[derive(Default)]
struct PendingState {
    closed: bool,
    waiters: HashMap<String, oneshot::Sender<Value>>,
}

type Pending = Arc<Mutex<PendingState>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    Up,
    /// Reconnecting.
    Down,
    /// Closed for good.
    Closed,
}

/// What the latest welcome said.
#[derive(Clone, Debug, Default)]
struct Welcome {
    client_id: Option<String>,
    reconnect_token: Option<String>,
    resumed: bool,
    revision: u64,
}

pub struct Control {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    link: watch::Receiver<Link>,
    welcome: Arc<Mutex<Welcome>>,
}

impl Control {
    /// Connect, say hello and wait for the welcome. Events arrive on the
    /// returned receiver, in order. The connection ends when it drops.
    pub async fn connect(
        endpoint: &Endpoint,
        name: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)> {
        Self::start(endpoint, name, false).await
    }

    /// Like `connect`, but reconnect whenever the connection drops, with
    /// the reconnect token so Rex keeps this client, its attachments and
    /// its blocks if it can. Reports `Lost` and `Reconnected`.
    pub async fn connect_lasting(
        endpoint: &Endpoint,
        name: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)> {
        Self::start(endpoint, name, true).await
    }

    async fn start(
        endpoint: &Endpoint,
        name: &str,
        lasting: bool,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)> {
        let (ws, welcome) = open(endpoint, name, None).await?;
        let (out, out_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (link_tx, link) = watch::channel(Link::Up);
        let pending: Pending = Arc::default();
        let welcome = Arc::new(Mutex::new(welcome));
        let conn = Connection {
            endpoint: endpoint.clone(),
            name: name.to_owned(),
            lasting,
            pending: pending.clone(),
            events: events_tx,
            link: link_tx,
            welcome: welcome.clone(),
        };
        tokio::spawn(conn.run(ws, out_rx));
        Ok((
            Self {
                out,
                pending,
                next_id: AtomicU64::new(1),
                link,
                welcome,
            },
            events_rx,
        ))
    }

    /// This client's ID. It changes when a reconnect isn't `resumed`.
    pub fn client_id(&self) -> Option<String> {
        self.welcome.lock().unwrap().client_id.clone()
    }

    /// The API revision messages on this connection use (SPEC §10).
    pub fn revision(&self) -> u64 {
        self.welcome.lock().unwrap().revision
    }

    /// Call `method` and wait for its response, at most `CALL_TIMEOUT`,
    /// including any wait for a reconnect.
    pub async fn call(&self, method: &str, payload: Value) -> Result<Reply> {
        let deadline = Instant::now() + CALL_TIMEOUT;
        let mut link = self.link.clone();
        let state = tokio::time::timeout_at(deadline, link.wait_for(|l| *l != Link::Down))
            .await
            .map(|r| r.map(|l| *l));
        match state {
            Ok(Ok(Link::Up)) => {}
            Ok(_) => bail!("Rex control connection is closed"),
            Err(_) => bail!("Rex {method}: not connected to Rex"),
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut p = self.pending.lock().unwrap();
            if p.closed {
                bail!("Rex control connection is closed");
            }
            p.waiters.insert(id.clone(), tx);
        }
        let req = json!({"type": "request", "id": id, "method": method, "payload": payload});
        if self.out.send(Message::text(req.to_string())).is_err() {
            self.pending.lock().unwrap().waiters.remove(&id);
            bail!("Rex control connection is closed");
        }
        let resp = match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) => bail!("Rex control connection closed during {method}"),
            Err(_) => {
                self.pending.lock().unwrap().waiters.remove(&id);
                bail!("Rex {method} timed out");
            }
        };
        if let Some(err) = resp.get("error").filter(|e| !e.is_null()) {
            return Err(RexError {
                method: method.to_owned(),
                code: err["code"].as_str().unwrap_or("internal").to_owned(),
                message: err["message"].as_str().unwrap_or_default().to_owned(),
            }
            .into());
        }
        Ok(Reply {
            seq: resp["seq"].as_u64().unwrap_or(0),
            payload: resp["payload"].clone(),
        })
    }

    /// Close the connection and wait up to `wait` for Rex to close it too,
    /// so Rex drops this client now rather than keep it for a reconnect.
    pub async fn close(&self, wait: Duration) {
        let _ = self.out.send(Message::Close(None));
        let mut link = self.link.clone();
        let _ = tokio::time::timeout(wait, link.wait_for(|l| *l == Link::Closed)).await;
    }

    /// Call a block's own method, such as `com.superlogical.terminal.format`.
    pub async fn block_call(
        &self,
        method: &str,
        session_id: &str,
        block_id: &str,
        args: Value,
    ) -> Result<Value> {
        let payload = json!({"session_id": session_id, "block_id": block_id, "args": args});
        Ok(self.call(method, payload).await?.payload)
    }
}

/// Open the WebSocket, say hello (continuing the client of
/// `reconnect_token`, if given) and read the welcome, within
/// `HANDSHAKE_TIMEOUT`.
async fn open(
    endpoint: &Endpoint,
    name: &str,
    reconnect_token: Option<&str>,
) -> Result<(Ws, Welcome)> {
    tokio::time::timeout(
        rex::HANDSHAKE_TIMEOUT,
        handshake(endpoint, name, reconnect_token),
    )
    .await
    .with_context(|| format!("Rex at {endpoint}: no welcome in time"))?
}

async fn handshake(
    endpoint: &Endpoint,
    name: &str,
    reconnect_token: Option<&str>,
) -> Result<(Ws, Welcome)> {
    let mut ws = endpoint.websocket("/api/control", "rex.control.v1").await?;
    rex::test_stall_handshake().await;
    // Must arrive within 5 s, stay under 512 bytes and never be compressed.
    let mut hello = json!({
        "type": "hello",
        "api_revision": API_REVISION,
        "api_min_revision": API_MIN_REVISION,
        "client": {"kind": "cli", "platform": "linux", "name": name, "version": env!("CARGO_PKG_VERSION")},
    });
    if let Some(token) = reconnect_token {
        hello["reconnect_token"] = json!(token);
    }
    ws.send(Message::text(hello.to_string())).await?;

    let welcome = loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => break serde_json::from_str::<Value>(&t)?,
            // Status 1008 "no common API revision: ..." says which side to
            // update.
            Some(Ok(Message::Close(Some(frame)))) => bail!(
                "Rex at {endpoint} closed the connection before welcome: {} ({})",
                frame.reason,
                u16::from(frame.code)
            ),
            Some(Ok(Message::Close(None))) => {
                bail!("Rex at {endpoint} closed the connection before welcome")
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e).context("waiting for welcome"),
            None => bail!("Rex at {endpoint} closed the connection before welcome"),
        }
    };
    Ok((ws, read_welcome(endpoint, &welcome)?))
}

fn read_welcome(endpoint: &Endpoint, welcome: &Value) -> Result<Welcome> {
    if welcome["type"] != "welcome" || welcome["protocol"] != "rex.control.v1" {
        bail!("unexpected first message from Rex: {welcome}");
    }
    // The server picks the newest revision both sides speak; every later
    // message uses that revision's shapes.
    let revision = welcome["api_revision"].as_u64().unwrap_or(0);
    if !(API_MIN_REVISION..=API_REVISION).contains(&revision) {
        bail!(
            "Rex at {endpoint} speaks API revision {revision}; rex-herdr-cli needs {API_MIN_REVISION} to {API_REVISION}"
        );
    }
    let client = &welcome["client"];
    Ok(Welcome {
        client_id: client["id"].as_str().map(str::to_owned),
        reconnect_token: client["reconnect_token"].as_str().map(str::to_owned),
        resumed: client["resumed"].as_bool().unwrap_or(false),
        revision,
    })
}

/// The task that owns the WebSocket: sends requests, routes responses and
/// events, pings, and reconnects.
struct Connection {
    endpoint: Endpoint,
    name: String,
    lasting: bool,
    pending: Pending,
    events: mpsc::UnboundedSender<Incoming>,
    link: watch::Sender<Link>,
    welcome: Arc<Mutex<Welcome>>,
}

/// How `serve` ended.
enum Served {
    /// We closed it, or `Control` was dropped.
    Closed,
    /// It dropped, or Rex closed it.
    Dropped,
}

impl Connection {
    async fn run(self, mut ws: Ws, mut out_rx: mpsc::UnboundedReceiver<Message>) {
        loop {
            let served = self.serve(ws, &mut out_rx).await;
            // Responses to requests in flight are lost (Rex docs,
            // "Reconnecting"): fail them now.
            self.pending.lock().unwrap().waiters.clear();
            if matches!(served, Served::Closed) || !self.lasting {
                break;
            }
            if rex::test_drop_fresh() {
                self.welcome.lock().unwrap().reconnect_token = None;
            }
            let _ = self.link.send(Link::Down);
            let _ = self.events.send(Incoming::Lost);
            match self.reconnect(&mut out_rx).await {
                Some(new) => ws = new,
                None => break,
            }
        }
        // Closed for good: dropping the senders fails every waiting request,
        // and `closed` fails every later one.
        {
            let mut p = self.pending.lock().unwrap();
            p.closed = true;
            p.waiters.clear();
        }
        let _ = self.link.send(Link::Closed);
    }

    /// Serve one WebSocket until it ends. Dropping it on return closes the
    /// socket without a close frame unless we sent one.
    async fn serve(&self, mut ws: Ws, out_rx: &mut mpsc::UnboundedReceiver<Message>) -> Served {
        let mut ping = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
        let mut heard = Instant::now();
        let test_drop = rex::test_drop_every();
        let drop_at = tokio::time::sleep(test_drop.unwrap_or(Duration::MAX / 4));
        tokio::pin!(drop_at);
        let mut closing = false;
        loop {
            tokio::select! {
                msg = out_rx.recv() => {
                    let Some(msg) = msg else { return Served::Closed };
                    closing |= matches!(msg, Message::Close(_));
                    if !send_within(&mut ws, msg).await {
                        return if closing { Served::Closed } else { Served::Dropped };
                    }
                }
                frame = ws.next() => match frame {
                    Some(Ok(msg)) => {
                        heard = Instant::now();
                        if let Message::Text(text) = msg {
                            self.route(&text);
                        }
                    }
                    // A close frame from Rex (say 1008 "event backlog
                    // exceeded") or a dropped socket.
                    _ => return if closing { Served::Closed } else { Served::Dropped },
                },
                _ = ping.tick() => {
                    if heard.elapsed() > DEAD_AFTER
                        || !send_within(&mut ws, Message::Ping(Vec::new().into())).await
                    {
                        return if closing { Served::Closed } else { Served::Dropped };
                    }
                }
                _ = &mut drop_at, if test_drop.is_some() && !closing => return Served::Dropped,
            }
        }
    }

    fn route(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return;
        };
        match v["type"].as_str() {
            Some("response") => {
                let id = v["id"].as_str().unwrap_or_default().to_owned();
                let waiter = self.pending.lock().unwrap().waiters.remove(&id);
                if let Some(tx) = waiter {
                    let _ = tx.send(v);
                }
            }
            Some("event") => {
                let _ = self.events.send(Incoming::Event(v));
            }
            _ => {} // unknown types are skipped, as the docs require
        }
    }

    /// Open a new connection with the latest reconnect token, retrying
    /// until it works. None if `Control` closed or went away meanwhile.
    async fn reconnect(&self, out_rx: &mut mpsc::UnboundedReceiver<Message>) -> Option<Ws> {
        let mut backoff = rex::Backoff::new();
        loop {
            let wait = tokio::time::sleep(backoff.next_delay());
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    msg = out_rx.recv() => match msg {
                        None | Some(Message::Close(_)) => return None,
                        // `call` waits for the link; anything else is stale.
                        Some(_) => continue,
                    },
                    _ = &mut wait => break,
                }
            }
            let token = self.welcome.lock().unwrap().reconnect_token.clone();
            if let Ok((ws, welcome)) = open(&self.endpoint, &self.name, token.as_deref()).await {
                let resumed = welcome.resumed;
                *self.welcome.lock().unwrap() = welcome;
                let _ = self.link.send(Link::Up);
                let _ = self.events.send(Incoming::Reconnected { resumed });
                return Some(ws);
            }
        }
    }
}

/// Send `msg`, giving up if the socket can't take it within `DEAD_AFTER`.
async fn send_within(ws: &mut Ws, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(DEAD_AFTER, ws.send(msg)).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Control` with no connection task; keep the sender alive.
    fn control(link: Link, pending: Pending) -> (Control, watch::Sender<Link>) {
        let (out, _out_rx) = mpsc::unbounded_channel();
        let (link_tx, link) = watch::channel(link);
        let c = Control {
            out,
            pending,
            next_id: AtomicU64::new(1),
            link,
            welcome: Arc::default(),
        };
        (c, link_tx)
    }

    /// A request made after the connection ended fails at once instead of
    /// waiting for a response that can't come.
    #[tokio::test]
    async fn call_after_close_fails() {
        let pending: Pending = Arc::default();
        pending.lock().unwrap().closed = true;
        let (c, _link) = control(Link::Up, pending.clone());
        let r = tokio::time::timeout(Duration::from_secs(1), c.call("session.list", json!({})))
            .await
            .expect("call returned");
        assert!(r.is_err());
        assert!(pending.lock().unwrap().waiters.is_empty());
        let (c, _link) = control(Link::Closed, Arc::default());
        assert!(c.call("session.list", json!({})).await.is_err());
    }

    /// While reconnecting, a call waits instead of sending into a dead
    /// socket, and gives up after `CALL_TIMEOUT`.
    #[tokio::test(start_paused = true)]
    async fn call_waits_for_reconnect() {
        let (c, _link) = control(Link::Down, Arc::default());
        let started = Instant::now();
        let Err(e) = c.call("session.list", json!({})).await else {
            panic!("call succeeded")
        };
        assert!(e.to_string().contains("not connected"), "{e}");
        assert!(started.elapsed() >= CALL_TIMEOUT);
    }

    #[test]
    fn welcome_revisions() {
        let ep = Endpoint::Unix("/x".into());
        let w = |rev: u64| {
            json!({"type": "welcome", "protocol": "rex.control.v1", "api_revision": rev,
                   "client": {"id": "client:1", "reconnect_token": "t", "resumed": true}})
        };
        let got = read_welcome(&ep, &w(17)).unwrap();
        assert_eq!(got.revision, 17);
        assert_eq!(got.reconnect_token.as_deref(), Some("t"));
        assert!(got.resumed);
        assert_eq!(read_welcome(&ep, &w(29)).unwrap().revision, 29);
        let old = read_welcome(&ep, &w(16)).unwrap_err().to_string();
        assert!(old.contains("needs 17 to 29"), "{old}");
    }
}
