//! Finding a Rex server and opening WebSockets to it.

use anyhow::{Context, Result, bail};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, client_async_tls_with_config};

/// API revision this client is written for (docs/SPEC.md §10).
pub const API_REVISION: u64 = 29;
/// Oldest API revision this client can use: the one `dev` runs. What
/// differs from `API_REVISION` is listed in SPEC §10.
pub const API_MIN_REVISION: u64 = 17;

/// A Unix socket or a TCP connection, so both kinds of server give one
/// WebSocket type.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub type Ws = WebSocketStream<MaybeTlsStream<Box<dyn Io>>>;

/// Give up on opening a connection after this long: a server that is
/// asleep or off the tailnet would otherwise hang the TCP connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Give up on a whole handshake (connect, TLS, upgrade, then hello and
/// welcome) after this long. A link that goes silent just after the upgrade
/// would otherwise leave the wait for the welcome hanging for good: nothing
/// is unacknowledged, so TCP never notices.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(CONNECT_TIMEOUT.as_secs() + 5);

/// TCP keepalive on wss sockets: probe after this much silence, then every
/// `KEEPALIVE_INTERVAL`, so the kernel drops a dead link even while nothing
/// is being sent.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
const KEEPALIVE_RETRIES: u32 = 4;

/// Waits between reconnect attempts: doubling from 250 ms to 5 s, and to
/// 30 s once the server has been unreachable for `SLOW_AFTER` (a laptop
/// asleep all night). Each wait is jittered down by up to half, so the
/// panes that lost one server don't all retry at the same moment.
pub struct Backoff {
    since: std::time::Instant,
    delay: Duration,
}

const BACKOFF_FIRST: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(5);
const BACKOFF_SLOW_MAX: Duration = Duration::from_secs(30);
const SLOW_AFTER: Duration = Duration::from_secs(180);

impl Backoff {
    pub fn new() -> Self {
        Self {
            since: std::time::Instant::now(),
            delay: BACKOFF_FIRST,
        }
    }

    /// How long to wait before the next attempt.
    pub fn next_delay(&mut self) -> Duration {
        let wait = self.delay.mul_f64(1.0 - 0.5 * random_fraction());
        let max = if self.since.elapsed() < SLOW_AFTER {
            BACKOFF_MAX
        } else {
            BACKOFF_SLOW_MAX
        };
        self.delay = (self.delay * 2).min(max);
        wait
    }
}

/// A number in [0, 1) that differs between processes and calls; good
/// enough for jitter.
fn random_fraction() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    (h.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// `REX_HERDR_TEST_DROP_EVERY=<seconds>`: drop every Rex connection this
/// long after it opens, without a close frame, as a lost network would.
/// For testing reconnects (tools/m4-check.sh).
pub fn test_drop_every() -> Option<Duration> {
    let secs: f64 = std::env::var("REX_HERDR_TEST_DROP_EVERY")
        .ok()?
        .parse()
        .ok()?;
    (secs > 0.0).then(|| Duration::from_secs_f64(secs))
}

/// `REX_HERDR_TEST_STALL_HANDSHAKE=<n>`: the n-th handshake this process
/// starts (1 is the first) goes silent after the WebSocket upgrade: it
/// neither sends its hello nor reads, as on a link that died just then.
/// For testing `HANDSHAKE_TIMEOUT` (tools/m4-check.sh).
pub async fn test_stall_handshake() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STARTED: AtomicU64 = AtomicU64::new(0);
    let n = STARTED.fetch_add(1, Ordering::Relaxed) + 1;
    let stall = std::env::var("REX_HERDR_TEST_STALL_HANDSHAKE")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    if stall == Some(n) {
        std::future::pending::<()>().await;
    }
}

/// `REX_HERDR_TEST_DROP_FRESH=1`: reconnect control connections as a new
/// client, as when Rex no longer keeps the old one (away over 60 s).
pub fn test_drop_fresh() -> bool {
    std::env::var_os("REX_HERDR_TEST_DROP_FRESH").is_some_and(|v| v == "1")
}

/// Where a Rex server listens: a local Unix socket, or a remote server's
/// HTTPS listener (built-in Tailscale, `wss://<node>.<tailnet>.ts.net`).
#[derive(Clone, Debug, PartialEq)]
pub enum Endpoint {
    Unix(PathBuf),
    Wss { host: String, port: u16 },
}

impl Endpoint {
    /// `None` means the local server: `$XDG_RUNTIME_DIR/rex/server.sock`,
    /// else `/run/user/<uid>/rex/server.sock`. The last fallback matters in
    /// panes started without a desktop environment, such as the
    /// `rex-local` Herdr session (issue 003).
    pub fn resolve(server: Option<&str>) -> Result<Self> {
        if let Some(addr) = server {
            return Self::parse(addr);
        }
        let runtime = match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => {
                let uid = std::fs::metadata("/proc/self")
                    .context("reading own uid")?
                    .uid();
                PathBuf::from(format!("/run/user/{uid}"))
            }
        };
        Ok(Self::Unix(runtime.join("rex/server.sock")))
    }

    /// Read a server address: `unix:///path`, an absolute socket path,
    /// `wss://host[:port]`, `https://host[:port]`, or a bare `host[:port]`
    /// such as `studio.tail1234.ts.net` (like `rex -S`). The port defaults
    /// to 443.
    pub fn parse(addr: &str) -> Result<Self> {
        if let Some(path) = addr.strip_prefix("unix://") {
            return Ok(Self::Unix(path.into()));
        }
        if addr.starts_with('/') {
            return Ok(Self::Unix(addr.into()));
        }
        let rest = match addr.split_once("://") {
            Some(("wss" | "https", rest)) => rest,
            Some((scheme, _)) => bail!(
                "unsupported Rex server address {addr:?}: use unix://, wss://, https:// or a host name, not {scheme}://"
            ),
            None => addr,
        };
        let hostport = rest.trim_end_matches('/');
        if hostport.is_empty() || hostport.contains('/') {
            bail!(
                "unsupported Rex server address {addr:?}: expected a host name, maybe with :port"
            );
        }
        let (host, port) = match hostport.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(':') => (
                host,
                port.parse()
                    .with_context(|| format!("bad port in Rex server address {addr:?}"))?,
            ),
            _ => (hostport, 443),
        };
        Ok(Self::Wss {
            host: host.to_owned(),
            port,
        })
    }

    /// Open a WebSocket at `path` (e.g. `/api/control`) with `subprotocol`.
    pub async fn websocket(&self, path: &str, subprotocol: &str) -> Result<Ws> {
        tokio::time::timeout(CONNECT_TIMEOUT, self.open(path, subprotocol))
            .await
            .with_context(|| format!("connecting to Rex at {self}: timed out"))?
    }

    async fn open(&self, path: &str, subprotocol: &str) -> Result<Ws> {
        let (stream, url): (Box<dyn Io>, String) = match self {
            Self::Unix(socket) => {
                let s = UnixStream::connect(socket)
                    .await
                    .with_context(|| format!("connecting to Rex at {self}"))?;
                // Over a Unix socket any host name works (Rex docs, "Endpoints").
                (Box::new(s), format!("ws://localhost{path}"))
            }
            Self::Wss { host, port } => {
                let s = TcpStream::connect((host.as_str(), *port))
                    .await
                    .with_context(|| format!("connecting to Rex at {self}"))?;
                // Keys are small writes; don't hold them back (Nagle).
                s.set_nodelay(true)?;
                let keepalive = socket2::TcpKeepalive::new()
                    .with_time(KEEPALIVE_IDLE)
                    .with_interval(KEEPALIVE_INTERVAL)
                    .with_retries(KEEPALIVE_RETRIES);
                socket2::SockRef::from(&s).set_tcp_keepalive(&keepalive)?;
                (Box::new(s), format!("wss://{host}:{port}{path}"))
            }
        };
        let mut req = url.into_client_request()?;
        req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_str(subprotocol)?,
        );
        // TLS for wss:// with the web's root certificates: Tailscale serves
        // real certificates for *.ts.net.
        let (ws, _) = client_async_tls_with_config(req, stream, None, None)
            .await
            .with_context(|| format!("WebSocket handshake for {path} at {self}"))?;
        Ok(ws)
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unix(socket) => write!(f, "unix://{}", socket.display()),
            Self::Wss { host, port: 443 } => write!(f, "wss://{host}"),
            Self::Wss { host, port } => write!(f, "wss://{host}:{port}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Backoff, Endpoint};
    use std::time::Duration;

    #[test]
    fn backoff_grows_with_jitter_and_slows_down() {
        let mut b = Backoff::new();
        let waits: Vec<Duration> = (0..8).map(|_| b.next_delay()).collect();
        assert!(waits[0] <= Duration::from_millis(250));
        assert!(waits[0] >= Duration::from_millis(125));
        assert!(waits.iter().all(|w| *w <= Duration::from_secs(5)));
        assert!(waits[7] >= Duration::from_millis(2500));
        // Offline for a few minutes: up to 30 s.
        b.since -= Duration::from_secs(200);
        let slow: Vec<Duration> = (0..6).map(|_| b.next_delay()).collect();
        assert!(slow[5] >= Duration::from_secs(15) && slow[5] <= Duration::from_secs(30));
    }

    fn wss(host: &str, port: u16) -> Endpoint {
        Endpoint::Wss {
            host: host.into(),
            port,
        }
    }

    #[test]
    fn parse_addresses() {
        let p = |a| Endpoint::parse(a).unwrap();
        assert_eq!(
            p("unix:///run/rex.sock"),
            Endpoint::Unix("/run/rex.sock".into())
        );
        assert_eq!(p("/run/rex.sock"), Endpoint::Unix("/run/rex.sock".into()));
        assert_eq!(p("wss://a.ts.net"), wss("a.ts.net", 443));
        assert_eq!(p("https://a.ts.net/"), wss("a.ts.net", 443));
        assert_eq!(p("a.ts.net"), wss("a.ts.net", 443));
        assert_eq!(p("a.ts.net:8443"), wss("a.ts.net", 8443));
        assert_eq!(p("wss://a.ts.net:8443").to_string(), "wss://a.ts.net:8443");
        assert_eq!(p("https://a.ts.net").to_string(), "wss://a.ts.net");
        for bad in ["ws://a", "http://a", "a.ts.net:x", "wss://a/api", ""] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }
}
