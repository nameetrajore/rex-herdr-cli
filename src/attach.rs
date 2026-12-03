//! `rex-herdr-cli attach`: one Rex terminal in the current terminal (a Herdr pane).
//! Plan A from docs/SPEC.md §8: drop the Ghostty snapshot, paint the screen
//! from `terminal.format`, then pass program output through.

use crate::agent::{self, Agents};
use crate::control::{Control, Incoming, RexError};
use crate::data::{DataConn, End, Rejected, Welcome};
use crate::desktop;
use crate::herdr;
use crate::queries::QueryFilter;
use crate::rex::Endpoint;
use crate::stream::{Item, Splitter};
use crate::target::{self, Target};
use crate::theme;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot};

/// Largest `terminal.write`, in bytes. A big paste in one request can pass
/// Rex's 1 MiB message limit once JSON-escaped (control bytes grow ~6×), and
/// Rex closes the connection for that.
const WRITE_CHUNK: usize = 64 * 1024;

/// How long to wait for each connection to close on exit.
const CLOSE_WAIT: Duration = Duration::from_millis(500);

/// Turn on focus reporting (mode 1004) for our pane.
const FOCUS_ON: &[u8] = b"\x1b[?1004h";

/// `--own focus` ignores focus-ins this soon after start. If focus moves to
/// the pane just as it turns on focus reporting (sync closing a leftover
/// workspace at start), Herdr sends a focus-in even with no client
/// attached; that isn't a person focusing the pane.
const FOCUS_SETTLE: Duration = Duration::from_secs(1);

/// While the block's size differs from the pane's, the pane is repainted
/// once output has been quiet this long (`View`)...
const MISMATCH_QUIET: Duration = Duration::from_millis(150);
/// ...or at the latest this long after output it doesn't show yet.
const MISMATCH_MAX_WAIT: Duration = Duration::from_millis(500);

/// Modes a program (or a clipped repaint) may have left on in our pane.
/// Written on exit.
const RESET: &str = "\x1b[0m\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[<u\x1b[?25h\x1b[?7h";

/// When `attach` takes the terminal's size from other clients (SPEC §7).
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub enum Own {
    /// Take ownership at start, like `tmux attach`.
    Start,
    /// Claim it only if nobody owns it; take it when the pane is focused or
    /// typed in. Used for panes `sync` creates, so starting `sync` doesn't
    /// resize every terminal on other devices.
    Focus,
}

pub async fn run(endpoint: &Endpoint, session: &str, block: &str, own: Own) -> Result<()> {
    // Survives dropped connections (laptop sleep, network change): Rex
    // keeps this client for 60 s, and the stream resumes (SPEC §4).
    let (rex, mut events) = Control::connect_lasting(endpoint, "rex-herdr-cli attach").await?;
    let rex = Arc::new(rex);
    let t = target::resolve(&rex, session, block).await?;

    let conn = DataConn::open(endpoint, &rex, &t.session_id, &t.block_id).await?;
    let nonce = conn.welcome.nonce;
    let (data_tx, mut data_rx) = mpsc::unbounded_channel();
    let (stop_stream, stream_stop) = oneshot::channel();
    let stream = tokio::spawn(read_stream(
        endpoint.clone(),
        rex.clone(),
        t.clone(),
        conn,
        data_tx,
        stream_stop,
    ));

    // Register signals before anything slow: a new Herdr tab resizes its
    // panes right after they start, and a SIGWINCH that arrives before a
    // handler exists is ignored, leaving Rex at the wrong size. Tokio keeps
    // signals that arrive early until the main loop reads them.
    let mut winch = signal(SignalKind::window_change())?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let _guard = RawMode::enter()?;
    let mut stdin = spawn_stdin();
    let mut out = tokio::io::stdout();

    // Own the block at our size, then paint. Output that arrives meanwhile
    // waits in `data_rx` and is written after the paint (SPEC §8, the race).
    let (cols, rows) = crossterm::terminal::size().context("reading pane size")?;
    // The pane's colours, so Rex answers colour queries the way Herdr would.
    let (theme, typed, late_replies) = theme::query(&mut out, &mut stdin).await?;
    let theme = Arc::new(theme);
    // `--own focus` changes nothing in Rex until the pane is focused or typed
    // in: Rex applies a resize or theme from any client while a block has no
    // owner, so even an unviewed Herdr would otherwise resize terminals.
    if own == Own::Start {
        let take = json!({"session_id": t.session_id, "block_ids": [t.block_id], "mode": "take"});
        rex.call("session.own_block", take).await?;
        resize(&rex, &t, cols, rows).await?;
        apply_theme(&rex, &t, &theme).await?;
    }
    // Does the program in Rex want focus events? The repaint restores modes.
    let program_focus = Arc::new(AtomicBool::new(
        paint(&rex, &t, &mut out, false, true).await? == Some(true),
    ));
    if own == Own::Focus {
        // Ask Herdr to report focus to us; we take ownership on focus-in.
        out.write_all(FOCUS_ON).await?;
    }
    out.flush().await?;

    // Cleared when another client (Rex.app) takes the block; the next key
    // pressed here takes it back (SPEC open question 19).
    let owned = Arc::new(Ownership::new(own == Own::Start));
    // Set when we become the owner: repaint once the block has our size.
    let became_owner = Arc::new(tokio::sync::Notify::new());
    // Whether the pane can show output as it comes (`View`).
    let mut view = View::new((cols, rows));
    // The agent or program in the terminal, reported to Herdr.
    let mut agents = match herdr::Pane::current() {
        Some(pane) => Some(Agents::start(pane, &rex, &t).await),
        None => None,
    };
    let mut screen_check = tokio::time::interval(agent::SCREEN_INTERVAL);
    let mut input = spawn_input(
        rex.clone(),
        t.clone(),
        owned.clone(),
        stdin,
        typed,
        late_replies,
        Focus {
            claim_on_focus: own == Own::Focus,
            claim_from: Instant::now() + FOCUS_SETTLE,
            theme: theme.clone(),
            became_owner: became_owner.clone(),
            program_wants: program_focus.clone(),
        },
    );
    let mut splitter = Splitter::new(nonce);
    // The program's last title, set again after a reconnect notice.
    let mut title = String::new();
    // Rex's terminal answers queries; Herdr must not answer them again.
    let mut queries = QueryFilter::default();

    let result: Result<()> = loop {
        tokio::select! {
            chunk = data_rx.recv() => match chunk {
                Some(Chunk::Reopened { nonce }) => {
                    // A new stream: its nonce marks Rex's messages, and it
                    // starts with a snapshot we skip, so paint again.
                    splitter = Splitter::new(nonce);
                    queries = QueryFilter::default();
                    match repaint(&rex, &t, &mut out, &mut view, own).await {
                        Ok(focus) => program_focus.store(focus == Some(true), Ordering::Relaxed),
                        Err(e) => break Err(e.context("repainting after a new stream")),
                    }
                }
                Some(Chunk::Bytes(bytes)) => {
                    for item in splitter.feed(&bytes) {
                        match item {
                            Item::Snapshot(_) => {} // Plan A: never shown
                            Item::Output(b) => {
                                let b = queries.feed(&b);
                                if view.fits() {
                                    out.write_all(&b).await?;
                                } else {
                                    view.missed_output(Instant::now());
                                }
                                if let Some(a) = agents.as_mut() {
                                    a.saw_output();
                                }
                                if let Some(on) = focus_reporting(&b) {
                                    program_focus.store(on, Ordering::Relaxed);
                                    // Keep Herdr reporting focus to us.
                                    if !on && own == Own::Focus {
                                        out.write_all(FOCUS_ON).await?;
                                    }
                                }
                            }
                            Item::Rex(msg) => {
                                if let Some(size) = resized_to(&msg) {
                                    view.block_resized(size, Instant::now());
                                }
                                on_rex_message(&mut out, &msg).await?
                            }
                        }
                    }
                    out.flush().await?;
                }
                Some(Chunk::Ended(End::BlockClosed)) => break Ok(()),
                Some(Chunk::Ended(end)) => break Err(anyhow::anyhow!("Rex stream ended: {end}")),
                None => break Ok(()),
            },
            ev = events.recv() => match ev {
                Some(Incoming::Event(ev)) => {
                    if let Some(a) = agents.as_mut() {
                        a.on_event(&t, &ev).await;
                    }
                    if on_event(&rex, &t, &owned, &theme, &mut out, &mut title, &ev).await? {
                        view.repaint_now();
                    }
                }
                Some(Incoming::Lost) => {
                    out.write_all(format!("\x1b]2;rex-herdr-cli: reconnecting to {endpoint}\x07").as_bytes())
                        .await?;
                    out.flush().await?;
                }
                Some(Incoming::Reconnected { resumed }) => {
                    if let Err(e) = on_reconnect(&rex, &t, &owned, &became_owner, &theme, resumed).await {
                        break Err(e.context("attaching again after a reconnect"));
                    }
                    if let Some(a) = agents.as_mut() {
                        a.refresh(&rex, &t).await;
                    }
                    out.write_all(format!("\x1b]2;{title}\x07").as_bytes()).await?;
                    out.flush().await?;
                }
                None => break Err(anyhow::anyhow!("Rex control connection closed")),
            },
            _ = winch.recv() => {
                if let Ok((c, r)) = crossterm::terminal::size() {
                    view.pane_resized((c, r), Instant::now());
                    // Only the owner sizes the block; while nobody owns it
                    // Rex takes a resize from anyone, and that would resize
                    // it on other devices.
                    if owned.is_ours() {
                        resize(&rex, &t, c, r).await?;
                    }
                }
            }
            _ = became_owner.notified() => view.repaint_now(),
            _ = sleep_until(view.repaint_at()) => view.repaint_now(),
            done = &mut input => break match done {
                // Stdin closed: the pane is going away.
                Ok(Ok(())) => Ok(()),
                // Typing would silently stop working; exit so the pane
                // closes and `sync` starts a fresh one.
                Ok(Err(e)) => Err(e.context("sending input to Rex")),
                Err(e) => Err(anyhow::anyhow!("input task failed: {e}")),
            },
            _ = hup.recv() => break Ok(()),
            _ = term.recv() => break Ok(()),
            _ = screen_check.tick() => {
                if let Some(a) = agents.as_mut() {
                    a.tick().await;
                }
            }
        }
        if view.repaint_due() {
            // Not fatal: the pane only shows an older screen until the
            // next repaint.
            if let Ok(focus) = repaint(&rex, &t, &mut out, &mut view, own).await {
                program_focus.store(focus == Some(true), Ordering::Relaxed);
            }
        }
    };
    input.abort();
    if let Some(a) = agents.as_mut() {
        a.release().await;
    }
    // Close both connections, so Rex drops this client and its stream now
    // instead of keeping them for a resume. Best effort, and before writing
    // to a pane that may be gone: the process exits right after (main.rs).
    let _ = stop_stream.send(());
    let _ = tokio::time::timeout(CLOSE_WAIT, stream).await;
    rex.close(CLOSE_WAIT).await;
    out.write_all(RESET.as_bytes()).await?;
    out.flush().await?;
    result
}

fn format_args() -> Value {
    // Everything except the palette: the pane keeps Herdr's colours (SPEC
    // open question 17).
    let mut a = json!({"format": "vt"});
    for extra in [
        "charsets",
        "cursor",
        "hyperlink",
        "keyboard",
        "kitty_keyboard",
        "modes",
        "protection",
        "pwd",
        "scrolling_region",
        "style",
        "tabstops",
    ] {
        a[format!("extra_{extra}")] = json!(true);
    }
    a
}

async fn resize(rex: &Control, t: &Target, cols: u16, rows: u16) -> Result<()> {
    rex.block_call(
        "com.superlogical.terminal.resize",
        &t.session_id,
        &t.block_id,
        json!({"columns": cols.max(1), "rows": rows.max(1)}),
    )
    .await?;
    Ok(())
}

async fn on_rex_message(out: &mut tokio::io::Stdout, msg: &Value) -> Result<()> {
    if msg["type"] == "child_exited" {
        let code = &msg["exit_code"];
        out.write_all(
            format!("\r\n\x1b[0;2m[rex: program exited with code {code}]\x1b[0m\r\n").as_bytes(),
        )
        .await?;
    }
    // resize: handled by `View`.
    // theme: ignored; the pane keeps Herdr's colours.
    Ok(())
}

/// The size in a Rex `resize` message.
fn resized_to(msg: &Value) -> Option<(u16, u16)> {
    if msg["type"] != "resize" {
        return None;
    }
    let size = |v: &Value| v.as_u64().map(|n| u16::try_from(n).unwrap_or(u16::MAX));
    Some((size(&msg["cols"])?, size(&msg["rows"])?))
}

/// The control connection came back. Events sent while away are lost, and
/// if Rex didn't keep our client it is attached to nothing and owns
/// nothing: attach again, and once attached ask for the block back if we
/// owned it (`request`, so a client that took it meanwhile keeps it).
async fn on_reconnect(
    rex: &Control,
    t: &Target,
    owned: &Ownership,
    became_owner: &tokio::sync::Notify,
    theme: &Option<Value>,
    resumed: bool,
) -> Result<()> {
    let was_ours = owned.reconnected(resumed);
    if !resumed {
        rex.call("session.attach", json!({"session_id": t.session_id}))
            .await?;
    }
    if was_ours {
        claim(rex, t, owned, became_owner, theme, "request").await;
    }
    Ok(())
}

/// Session events for our block: clipboard copies, titles, bells and
/// ownership changes. Everything else is ignored. Returns whether Rex just
/// passed the block to us.
async fn on_event(
    rex: &Control,
    t: &Target,
    owned: &Ownership,
    theme: &Option<Value>,
    out: &mut tokio::io::Stdout,
    title: &mut String,
    ev: &Value,
) -> Result<bool> {
    let outer = &ev["payload"];
    if outer["type"] != "session_event" || outer["payload"]["session_id"] != t.session_id.as_str() {
        return Ok(false);
    }
    let event = &outer["payload"]["event"];
    let p = &event["payload"];
    if p["block_id"] != t.block_id.as_str() {
        return Ok(false);
    }
    match (event["type"].as_str(), p["name"].as_str()) {
        (Some("block_owner_changed"), _) => {
            let ours = rex.client_id().is_some_and(|me| p["owner"] == me.as_str());
            let was_ours = owned.on_event(ours, ev["seq"].as_u64().unwrap_or(0));
            if ours && !was_ours {
                // Rex passed the block back to us (we were next in line) at
                // the size we last asked for; the pane may have changed since.
                if let Ok((c, r)) = crossterm::terminal::size() {
                    let _ = resize(rex, t, c, r).await;
                }
                let _ = apply_theme(rex, t, theme).await;
                return Ok(true);
            }
        }
        (Some("block_event"), Some("clipboard_written")) => {
            let data = &p["payload"];
            let text = match data["text"].as_str() {
                Some(text) => Ok(text.to_owned()),
                None if data["bytes"].as_u64().unwrap_or(0) > 0 => {
                    read_clipboard(rex, t, data["id"].as_u64()).await
                }
                None => Ok(String::new()),
            };
            // Never fatal: the terminal keeps working without a clipboard.
            if !desktop::has_wayland() {
                if let Ok(text) = text {
                    use base64::Engine;
                    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
                    out.write_all(format!("\x1b]52;c;{b64}\x07").as_bytes())
                        .await?;
                    out.flush().await?;
                }
            } else if let Err(e) = text.and_then(|text| Ok(desktop::copy(&text)?)) {
                out.write_all(format!("\x1b]2;rex-herdr-cli: copy failed: {e:#}\x07").as_bytes())
                    .await?;
            }
        }
        (Some("block_event"), Some("title_changed")) => {
            *title = p["payload"]["title"]
                .as_str()
                .unwrap_or_default()
                .replace(['\x07', '\x1b'], "");
            out.write_all(format!("\x1b]2;{title}\x07").as_bytes())
                .await?;
            out.flush().await?;
        }
        (Some("block_event"), Some("bell")) => {
            out.write_all(b"\x07").await?;
            out.flush().await?;
        }
        _ => {}
    }
    Ok(false)
}

/// Read a copy too large for its event, in parts.
async fn read_clipboard(rex: &Control, t: &Target, id: Option<u64>) -> Result<String> {
    let mut text = String::new();
    loop {
        let args = json!({"id": id.unwrap_or(0), "offset": text.len()});
        let part = rex
            .block_call(
                "com.superlogical.terminal.clipboard_read",
                &t.session_id,
                &t.block_id,
                args,
            )
            .await?;
        text.push_str(part["data"].as_str().unwrap_or_default());
        if part["eof"].as_bool().unwrap_or(true) || part["data"].as_str().is_none_or(str::is_empty)
        {
            return Ok(text);
        }
    }
}

/// Clear the pane (and its scrollback, which the paint fills again) and
/// draw the block's screen and scrollback from `terminal.format`. `clip`
/// is for a pane whose size differs from the block's: lines are cut at the
/// pane's width instead of wrapping (the rest of a longer line overwrites
/// the last column), the bottom of the block's screen ends at the bottom of
/// the pane when it has to scroll. Keep the block's cursor if its rows
/// fit; otherwise its absolute row would land in the wrong place. Returns
/// whether the program turned focus reporting on or off, if it did.
async fn paint(
    rex: &Control,
    t: &Target,
    out: &mut tokio::io::Stdout,
    clip: bool,
    keep_cursor: bool,
) -> Result<Option<bool>> {
    let mut args = format_args();
    if !keep_cursor {
        args["extra_cursor"] = json!(false);
    }
    if clip {
        args["extra_scrolling_region"] = json!(false);
    }
    let screen = rex
        .block_call(
            "com.superlogical.terminal.format",
            &t.session_id,
            &t.block_id,
            args,
        )
        .await?;
    let screen = screen["content"].as_str().unwrap_or_default();
    out.write_all(b"\x1b[0m\x1b[H\x1b[2J\x1b[3J").await?;
    // Autowrap: off to clip; else on, unless the screen's modes turn it off.
    out.write_all(if clip { b"\x1b[?7l" } else { b"\x1b[?7h" })
        .await?;
    out.write_all(screen.as_bytes()).await?;
    Ok(focus_reporting(screen.as_bytes()))
}

/// `paint`, clipped if the pane's size differs from the block's, then ask
/// Herdr for focus reports again (`--own focus`).
async fn repaint(
    rex: &Control,
    t: &Target,
    out: &mut tokio::io::Stdout,
    view: &mut View,
    own: Own,
) -> Result<Option<bool>> {
    view.painted();
    let focus = paint(rex, t, out, !view.fits(), view.keep_cursor()).await?;
    if own == Own::Focus {
        out.write_all(FOCUS_ON).await?;
    }
    out.flush().await?;
    Ok(focus)
}

/// Whether the pane can pass the block's output through as it comes, and
/// when to repaint it. Output is laid out for the block's size: a program
/// that places rows absolutely (pi does) puts rows past the pane's last row
/// on the last row, and full-width lines wrap and scroll a narrower pane.
/// So while the sizes differ (another device owns the block), the pane
/// shows clipped repaints instead, and when they match again it is
/// repainted in full, whatever the program redraws.
struct View {
    pane: (u16, u16),
    /// The block's size from the stream's last `resize` message.
    block: Option<(u16, u16)>,
    /// Output the pane doesn't show yet: when the first and last arrived.
    missed: Option<(Instant, Instant)>,
    /// Repaint as soon as the main loop gets to it.
    now: bool,
}

impl View {
    fn new(pane: (u16, u16)) -> Self {
        Self {
            pane,
            block: None,
            missed: None,
            now: false,
        }
    }

    /// Output can be shown as it comes. Until the stream's first `resize`
    /// it is assumed to: attach paints before reading it.
    fn fits(&self) -> bool {
        self.block.is_none_or(|b| b == self.pane)
    }

    fn keep_cursor(&self) -> bool {
        // A new unowned block can still be at Rex's default 24 rows.
        // Its cursor is more useful than the serializer's last blank line.
        self.block.is_none_or(|(_, rows)| rows <= self.pane.1)
    }

    fn missed_output(&mut self, at: Instant) {
        let first = self.missed.map_or(at, |(first, _)| first);
        self.missed = Some((first, at));
    }

    /// The size changed on one side: repaint in full at once if the sizes
    /// match now, else clipped once output settles.
    fn changed(&mut self, at: Instant) {
        if self.fits() {
            self.now = true;
        } else {
            self.missed_output(at);
        }
    }

    fn block_resized(&mut self, size: (u16, u16), at: Instant) {
        let before = self.block.replace(size);
        // The first `resize` after attach's paint changes nothing if the
        // sizes match.
        if before != Some(size) && (before.is_some() || !self.fits()) {
            self.changed(at);
        }
    }

    fn pane_resized(&mut self, size: (u16, u16), at: Instant) {
        if size != self.pane {
            self.pane = size;
            self.changed(at);
        }
    }

    fn repaint_now(&mut self) {
        self.now = true;
    }

    /// When a clipped repaint is due, if one is.
    fn repaint_at(&self) -> Option<Instant> {
        self.missed
            .map(|(first, last)| (last + MISMATCH_QUIET).min(first + MISMATCH_MAX_WAIT))
    }

    fn repaint_due(&self) -> bool {
        self.now || self.repaint_at().is_some_and(|at| at <= Instant::now())
    }

    fn painted(&mut self) {
        self.now = false;
        self.missed = None;
    }
}

/// Sleep until `at`, or forever if None.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// What `read_stream` passes on, in order.
enum Chunk {
    Bytes(Vec<u8>),
    /// The stream was replaced by a new one with this nonce.
    Reopened {
        nonce: u64,
    },
    /// The stream ended for good.
    Ended(End),
}

/// Keep reading the stream; get it back after a drop (`restore`). Ends the
/// stream with status 1000 when `stop` fires.
async fn read_stream(
    endpoint: Endpoint,
    rex: Arc<Control>,
    t: Target,
    mut conn: DataConn,
    tx: mpsc::UnboundedSender<Chunk>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut received: u64 = 0;
    loop {
        let next = tokio::select! {
            next = conn.next() => next,
            // attach is exiting (or gone): end the stream on the server too.
            _ = &mut stop => return conn.finish().await,
        };
        let end = match next {
            Ok(bytes) => {
                received += bytes.len() as u64;
                if tx.send(Chunk::Bytes(bytes)).is_err() {
                    return conn.finish().await;
                }
                continue;
            }
            Err(End::BlockClosed) => return drop(tx.send(Chunk::Ended(End::BlockClosed))),
            Err(
                end @ End::Closed {
                    code: Some(1000 | 1008 | 1011),
                    ..
                },
            ) => return drop(tx.send(Chunk::Ended(end))),
            Err(end) => end,
        };
        // Status 1013 asks for a new stream; a drop or any other close may
        // resume.
        let resume = !matches!(
            end,
            End::Closed {
                code: Some(1013),
                ..
            }
        );
        let welcome = conn.welcome;
        // Stop reading the old connection before resuming (Rex docs).
        drop(conn);
        let restored = tokio::select! {
            r = restore(&endpoint, &rex, &t, welcome, received, resume) => r,
            _ = &mut stop => return,
        };
        match restored {
            Some((c, true)) => conn = c,
            Some((c, false)) => {
                conn = c;
                received = 0;
                let nonce = conn.welcome.nonce;
                if tx.send(Chunk::Reopened { nonce }).is_err() {
                    return conn.finish().await;
                }
            }
            None => return drop(tx.send(Chunk::Ended(end))),
        }
    }
}

/// Get a dropped stream back: resume it from byte `received` within Rex's
/// window (issue 010), else open a new one with a new ticket. Keeps trying
/// while Rex can't be reached (the control connection reconnects
/// meanwhile). Returns the connection and whether it was resumed, or None
/// when Rex says the block can't stream any more.
async fn restore(
    endpoint: &Endpoint,
    rex: &Control,
    t: &Target,
    welcome: Welcome,
    received: u64,
    mut resume: bool,
) -> Option<(DataConn, bool)> {
    let window = Duration::from_millis(welcome.resume_window_ms.into());
    let started = Instant::now();
    let mut backoff = crate::rex::Backoff::new();
    loop {
        if resume && started.elapsed() < window {
            match DataConn::resume(endpoint, welcome.token, received).await {
                Ok(c) => return Some((c, true)),
                // Rex no longer has the stream: start over.
                Err(e) if e.is::<Rejected>() => resume = false,
                // Not reachable yet: try resuming again.
                Err(_) => {
                    tokio::time::sleep(backoff.next_delay()).await;
                    continue;
                }
            }
        }
        match DataConn::open(endpoint, rex, &t.session_id, &t.block_id).await {
            Ok(c) => return Some((c, false)),
            Err(e) => {
                let code = e.downcast_ref::<RexError>().map(|r| r.code.as_str());
                // The block or session is gone. Anything else, such as
                // `conflict` before attach has attached again, may pass.
                if matches!(
                    code,
                    Some("not_found" | "session_not_found" | "bad_request")
                ) {
                    return None;
                }
            }
        }
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// Read stdin on a plain thread: Tokio's stdin keeps the runtime alive until
/// the next key arrives, which made `attach` hang after SIGTERM. The process
/// exits with `std::process::exit` (see main.rs), which ends the thread.
fn spawn_stdin() -> mpsc::UnboundedReceiver<Vec<u8>> {
    let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 8192];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    rx
}

/// Forward stdin as typed text, one call at a time so keys stay in order.
/// Ends with an error if a write fails, or Ok when stdin closes.
fn spawn_input(
    rex: Arc<Control>,
    t: Target,
    owned: Arc<Ownership>,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut carry: Vec<u8>,
    mut late_replies: theme::LateReplies,
    focus: Focus,
) -> tokio::task::JoinHandle<Result<()>> {
    tokio::spawn(async move {
        // `carry` starts with anything typed during startup.
        loop {
            if focus.claim_on_focus {
                let keep = focus.program_wants.load(Ordering::Relaxed);
                if take_focus_events(&mut carry, keep) == Some(true)
                    && !owned.is_ours()
                    && Instant::now() >= focus.claim_from
                {
                    claim(&rex, &t, &owned, &focus.became_owner, &focus.theme, "take").await;
                }
            }
            let text = take_utf8(&mut carry);
            if text.is_empty() {
                let Some(mut fresh) = rx.recv().await else {
                    return Ok(());
                };
                // Coalesce whatever else is already waiting into one call.
                while let Ok(more) = rx.try_recv() {
                    fresh.extend_from_slice(&more);
                }
                late_replies.strip(&mut fresh);
                carry.extend_from_slice(&fresh);
                continue;
            }
            if !owned.is_ours() {
                claim(&rex, &t, &owned, &focus.became_owner, &focus.theme, "take").await;
            }
            for part in utf8_chunks(&text, WRITE_CHUNK) {
                let args = json!({"data": part});
                let written = rex
                    .block_call(
                        "com.superlogical.terminal.write",
                        &t.session_id,
                        &t.block_id,
                        args,
                    )
                    .await;
                match written {
                    Ok(_) => {}
                    // Rex refused it: typing would silently stop working.
                    Err(e) if e.is::<RexError>() => return Err(e),
                    // Not connected for `CALL_TIMEOUT`: drop these keys, as
                    // a terminal over a dead link would, and go on.
                    Err(_) => break,
                }
            }
        }
    })
}

/// How `attach --own focus` treats focus events from its pane.
struct Focus {
    claim_on_focus: bool,
    /// Focus-ins before this are ignored (`FOCUS_SETTLE`).
    claim_from: Instant,
    /// Sent to Rex when we take the block.
    theme: Arc<Option<Value>>,
    /// Told when taking the block made it ours.
    became_owner: Arc<tokio::sync::Notify>,
    /// The program in Rex turned on focus reporting itself.
    program_wants: Arc<AtomicBool>,
}

/// Whether we own the block, from `block_owner_changed` events and
/// `own_block` results. Each update carries its control-connection seq: a
/// result only describes the state before events with a higher seq, so a
/// result never overrides a newer event the main loop already applied.
struct Ownership(std::sync::Mutex<(bool, u64)>);

impl Ownership {
    fn new(ours: bool) -> Self {
        Self(std::sync::Mutex::new((ours, 0)))
    }

    fn is_ours(&self) -> bool {
        self.0.lock().unwrap().0
    }

    /// Apply a `block_owner_changed` event. Returns whether we owned the
    /// block before.
    fn on_event(&self, ours: bool, seq: u64) -> bool {
        let mut s = self.0.lock().unwrap();
        let was = s.0;
        *s = (ours, seq.max(s.1));
        was
    }

    /// A new control connection numbers its messages from 1 again. A client
    /// Rex didn't keep (`resumed` false) owns nothing, so until a claim
    /// succeeds nothing here may resize the block. Returns whether we owned
    /// the block before the connection dropped.
    fn reconnected(&self, resumed: bool) -> bool {
        let mut s = self.0.lock().unwrap();
        let was = s.0;
        *s = (was && resumed, 0);
        was
    }

    /// Apply an `own_block` result with response seq `seq`. Returns whether
    /// we own the block now.
    fn on_result(&self, ours: bool, seq: u64) -> bool {
        let mut s = self.0.lock().unwrap();
        if s.1 <= seq {
            *s = (ours, seq);
        }
        s.0
    }
}

/// Claim the block (`mode` `take` or `request`, as `session.own_block`
/// has them) and, if it is ours, size it to our pane.
async fn claim(
    rex: &Control,
    t: &Target,
    owned: &Ownership,
    became_owner: &tokio::sync::Notify,
    theme: &Option<Value>,
    mode: &str,
) {
    let own = json!({"session_id": t.session_id, "block_ids": [t.block_id], "mode": mode});
    let Ok(reply) = rex.call("session.own_block", own).await else {
        return;
    };
    let owner = &reply.payload["blocks"][0]["owner"];
    let ours = rex.client_id().is_some_and(|me| owner == me.as_str());
    if owned.on_result(ours, reply.seq) {
        if let Ok((c, r)) = crossterm::terminal::size() {
            let _ = resize(rex, t, c, r).await;
        }
        let _ = apply_theme(rex, t, theme).await;
        // Whatever the program redraws for the new size, the pane may still
        // show what it drew for another device's size.
        became_owner.notify_one();
    }
}

async fn apply_theme(rex: &Control, t: &Target, theme: &Option<Value>) -> Result<()> {
    if let Some(theme) = theme {
        rex.block_call(
            "com.superlogical.terminal.set_theme",
            &t.session_id,
            &t.block_id,
            theme.clone(),
        )
        .await?;
    }
    Ok(())
}

/// Remove focus reports (`ESC [ I`, `ESC [ O`) from input, keeping them if
/// `keep`. Returns the last focus state reported, if any.
fn take_focus_events(buf: &mut Vec<u8>, keep: bool) -> Option<bool> {
    let mut last = None;
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    while i < buf.len() {
        let ev = match &buf[i..] {
            [0x1b, b'[', b'I', ..] => Some(true),
            [0x1b, b'[', b'O', ..] => Some(false),
            _ => None,
        };
        match ev {
            Some(focused) => {
                last = Some(focused);
                if keep {
                    out.extend_from_slice(&buf[i..i + 3]);
                }
                i += 3;
            }
            None => {
                out.push(buf[i]);
                i += 1;
            }
        }
    }
    *buf = out;
    last
}

/// The last change to focus reporting (mode 1004) in program output, if
/// any: `ESC [ ? … 1004 … h` turns it on, `l` off.
fn focus_reporting(out: &[u8]) -> Option<bool> {
    let mut last = None;
    let mut i = 0;
    while let Some(off) = out[i..].windows(3).position(|w| w == b"\x1b[?") {
        let start = i + off + 3;
        let Some(len) = out[start..]
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b';'))
        else {
            break;
        };
        let fin = out[start + len];
        if (fin == b'h' || fin == b'l')
            && out[start..start + len]
                .split(|b| *b == b';')
                .any(|p| p == b"1004")
        {
            last = Some(fin == b'h');
        }
        i = start + len;
    }
    last
}

/// Take the valid UTF-8 prefix of `buf`, keeping an incomplete trailing
/// character for the next read. Invalid bytes become U+FFFD; that only
/// happens with legacy (non-SGR) mouse encoding.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    match std::str::from_utf8(buf) {
        Ok(s) => {
            let s = s.to_owned();
            buf.clear();
            s
        }
        Err(e) if e.error_len().is_none() => {
            let keep = buf.split_off(e.valid_up_to());
            String::from_utf8(std::mem::replace(buf, keep)).unwrap_or_default()
        }
        Err(_) => {
            let s = String::from_utf8_lossy(buf).into_owned();
            buf.clear();
            s
        }
    }
}

/// Split `s` into pieces of at most `max` bytes, at character boundaries.
fn utf8_chunks(mut s: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    while s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            // `max` is smaller than this character: send it whole.
            cut = s.chars().next().map_or(s.len(), char::len_utf8);
        }
        let (head, tail) = s.split_at(cut);
        out.push(head);
        s = tail;
    }
    if !s.is_empty() {
        out.push(s);
    }
    out
}

struct RawMode;

impl RawMode {
    fn enter() -> Result<Self> {
        crossterm::terminal::enable_raw_mode().context("switching the pane to raw mode")?;
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = crossterm::terminal::disable_raw_mode();
            print!("{RESET}");
            prev(info);
        }));
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MISMATCH_MAX_WAIT, MISMATCH_QUIET, Ownership, View, focus_reporting, take_focus_events,
        take_utf8, utf8_chunks,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn focus_events_and_mode() {
        let mut buf = b"a\x1b[Ib\x1b[O".to_vec();
        assert_eq!(take_focus_events(&mut buf, false), Some(false));
        assert_eq!(buf, b"ab");
        let mut buf = b"\x1b[O\x1b[I".to_vec();
        assert_eq!(take_focus_events(&mut buf, true), Some(true));
        assert_eq!(buf, b"\x1b[O\x1b[I");
        assert_eq!(focus_reporting(b"x\x1b[?1049;1004hy"), Some(true));
        assert_eq!(focus_reporting(b"\x1b[?1004h\x1b[?1004l"), Some(false));
        assert_eq!(focus_reporting(b"\x1b[?2004h"), None);
    }

    #[test]
    fn utf8_split_across_reads() {
        let mut buf = "é".as_bytes()[..1].to_vec();
        assert_eq!(take_utf8(&mut buf), "");
        buf.extend_from_slice(&"é".as_bytes()[1..]);
        buf.extend_from_slice(b"x");
        assert_eq!(take_utf8(&mut buf), "éx");
        assert!(buf.is_empty());
    }

    #[test]
    fn writes_split_at_char_boundaries() {
        assert_eq!(utf8_chunks("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(utf8_chunks("aéé", 2), ["a", "é", "é"]);
        assert_eq!(utf8_chunks("ab", 4), ["ab"]);
        assert_eq!(utf8_chunks("é", 1), ["é"]);
        assert!(utf8_chunks("", 4).is_empty());
        let big = "é".repeat(100_000);
        let parts = utf8_chunks(&big, super::WRITE_CHUNK);
        assert!(parts.iter().all(|p| p.len() <= super::WRITE_CHUNK));
        assert_eq!(parts.concat(), big);
    }

    #[test]
    fn own_block_result_does_not_override_newer_event() {
        // Rex.app took the block (event 7) after our take (response seq 5).
        let o = Ownership::new(false);
        assert!(!o.on_event(false, 7));
        assert!(!o.on_result(true, 5));
        assert!(!o.is_ours());
        // Our take's own event (6) arrives after the result: still ours.
        let o = Ownership::new(false);
        assert!(o.on_result(true, 5));
        assert!(o.on_event(true, 6));
        assert!(o.is_ours());
        // A result whose owner isn't us leaves us not owning it.
        let o = Ownership::new(true);
        assert!(!o.on_result(false, 3));
    }

    #[test]
    fn fresh_reconnect_owns_nothing_until_claimed() {
        // Rex kept our client: still ours.
        let o = Ownership::new(true);
        assert!(o.reconnected(true));
        assert!(o.is_ours());
        // A new client owns nothing, but remembers to ask for it back.
        let o = Ownership::new(true);
        assert!(o.reconnected(false));
        assert!(!o.is_ours());
        // Not ours before: nothing to ask for.
        let o = Ownership::new(false);
        assert!(!o.reconnected(false));
    }

    #[test]
    fn view_first_resize_at_pane_size_needs_no_repaint() {
        let mut v = View::new((80, 24));
        assert!(v.fits());
        v.block_resized((80, 24), Instant::now());
        assert!(v.fits() && !v.repaint_due() && v.repaint_at().is_none());
    }

    #[test]
    fn clipped_repaint_keeps_caret_when_rex_rows_fit() {
        let mut v = View::new((120, 48));
        v.block_resized((80, 24), std::time::Instant::now());
        assert!(!v.fits() && v.keep_cursor());
        v.block_resized((80, 60), std::time::Instant::now());
        assert!(!v.fits() && !v.keep_cursor());
    }

    #[test]
    fn view_other_size_repaints_clipped_once_output_settles() {
        let t0 = Instant::now();
        let mut v = View::new((80, 24));
        v.block_resized((83, 24), t0);
        assert!(!v.fits());
        assert_eq!(v.repaint_at(), Some(t0 + MISMATCH_QUIET));
        // Output keeps coming: wait for quiet, but not past the limit.
        let late = t0 + Duration::from_millis(400);
        v.missed_output(late);
        assert_eq!(v.repaint_at(), Some(t0 + MISMATCH_MAX_WAIT));
        v.painted();
        assert!(v.repaint_at().is_none() && !v.repaint_due());
    }

    #[test]
    fn view_repaints_at_once_when_sizes_match_again() {
        let t0 = Instant::now();
        let mut v = View::new((80, 24));
        v.block_resized((80, 30), t0);
        v.painted();
        // The pane takes the block back: Rex resizes it to the pane.
        v.block_resized((80, 24), t0);
        assert!(v.fits() && v.repaint_due());
        v.painted();
        // The pane changes size while another device owns the block at
        // that size.
        v.block_resized((100, 40), t0);
        v.painted();
        v.pane_resized((100, 40), t0);
        assert!(v.fits() && v.repaint_due());
        // A resize to the size it had changes nothing.
        v.painted();
        v.pane_resized((100, 40), t0);
        v.block_resized((100, 40), t0);
        assert!(!v.repaint_due());
    }
}
