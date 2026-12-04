//! `rex-herdr-cli sync`: mirror one Rex server into one Herdr session, and turn
//! layout changes made in Herdr into Rex calls (docs/SPEC.md §2, §3.2, §5).
//!
//! Rex session → Herdr workspace, window → tab, block → pane running
//! `rex-herdr-cli attach`. `sync` owns the whole Herdr session: on start it builds
//! the projection and closes everything else in it. Herdr changes made by a
//! person are turned into Rex calls (`twoway`); Herdr then follows the Rex
//! events, like for any other Rex client.
//!
//! Herdr's `layout.apply` builds a fresh tab and doesn't keep running
//! processes, so a structural change to a window (splits added, removed or
//! moved) rebuilds that tab and its panes re-attach and repaint. Ratio,
//! label and zoom changes are applied in place. Reconcile compares Rex with
//! what Herdr actually shows (`layout.export`), not with what sync last
//! built, so a tab whose shape Herdr already has (a user's split, close or
//! swap that Rex has followed) is kept as it is.

mod twoway;

use crate::control::{Control, Incoming};
use crate::herdr::Client;
use crate::hidden::Hidden;
use crate::rex::Endpoint;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// Full reconcile this often, to repair anything that drifted.
const HEAL_EVERY: Duration = Duration::from_secs(30);
/// Coalesce bursts of Rex events.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// Re-read the hidden-sessions file this often (`rex-herdr-cli unhide`).
const HIDDEN_POLL: Duration = Duration::from_secs(2);
/// Forget Herdr IDs sync retired, and reconcile's holds, after this long.
const RETIRED_FOR: Duration = Duration::from_secs(120);
/// Never take a pane's close for a person's this long after its process
/// ended (twoway), and for as long as a mirrored tab still has the pane:
/// reconcile can't replace it while Rex is unreachable.
const EXITED_FOR: Duration = Duration::from_secs(60);
/// An `attach` that exits this soon after its tab was built counts as a
/// failed build (see `Churn`).
const QUICK_EXIT: Duration = Duration::from_secs(10);
/// Failed builds in a row before sync waits to build a tab again. One or
/// two can be a person killing an `attach`; a loop gets to three in seconds.
const CHURN_AFTER: u32 = 3;
/// The first wait, doubling with each further failed build up to
/// `CHURN_MAX_WAIT`.
const CHURN_FIRST_WAIT: Duration = Duration::from_secs(10);
const CHURN_MAX_WAIT: Duration = Duration::from_secs(300);
/// A `workspace_created` event this soon after sync asked for a workspace
/// with that label is sync's own.
const CREATING_FOR: Duration = Duration::from_secs(30);
/// A `tab_renamed` event this soon after sync asked for that label is
/// sync's own, even if the call failed or sync has renamed the tab since.
const RENAMING_FOR: Duration = Duration::from_secs(30);
/// Follow a session's title and program changes at most this often: a
/// program may animate its title.
const NAME_EVERY: Duration = Duration::from_secs(1);
/// Longest tab name made from a terminal's title or program (`tab_name`).
const TAB_NAME_MAX: usize = 32;
/// How long reconcile leaves a change made in Herdr alone, waiting for its
/// events: Rex events often arrive first, and undoing the change would lose
/// it (see `Sync::hold`).
const HOLD: Duration = Duration::from_secs(3);
const TERMINAL: &str = "com.superlogical.terminal";
/// The flavor of blocks created for panes, tabs and workspaces made in Herdr.
pub(crate) const SHELL: &str = "com.superlogical.terminal.shell";

struct Mirror {
    session_id: String,
    label: String,
    workspace_id: Option<String>,
    tabs: Vec<TabMirror>,
}

struct TabMirror {
    /// Rex window ID, or "" for the placeholder of a session with no windows.
    window_id: String,
    tab_id: String,
    /// The label sync last set or sent to Rex; a rename event with this
    /// label is sync's own.
    label: String,
    /// What `layout.export` of this tab should give, as `exported_shape`
    /// renders it. Reconcile rebuilds the tab when Herdr's differs, such as
    /// when an `attach` exited and its pane closed.
    layout: String,
    /// Ratios sync last set or sent to Rex. A live ratio that differs is a
    /// person's (twoway).
    ratios: Vec<(Vec<bool>, f64)>,
    /// Rex block ID → Herdr pane ID, read from each pane's `attach` command.
    panes: HashMap<String, String>,
    /// The zoomed block, as sync last set or sent to Rex.
    zoomed: Option<String>,
}

/// How a window's tab fared since sync last built it. A tab whose `attach`
/// keeps exiting right away (Rex refusing the data connection with "limit
/// reached", say) is rebuilt with growing waits instead of in a loop.
struct Churn {
    built: Instant,
    /// The layout built (`TabMirror::layout`).
    layout: String,
    /// Builds in a row whose `attach` exited within `QUICK_EXIT`.
    quick_exits: u32,
    /// Don't build `layout` again before this.
    wait_until: Option<Instant>,
}

/// What names the tab of a window without a label of its own: its focused
/// terminal's title, else its program, else its directory, as Rex.app
/// shows it (`Sync::tab_name`). Kept current by the block's
/// `title_changed` and `process_changed` events.
struct TerminalName {
    session_id: String,
    title: String,
    program: Option<String>,
    cwd: Option<String>,
}

impl TerminalName {
    /// From a `process` result or `process_changed` event.
    fn set_process(&mut self, p: &Value) {
        let fg = &p["foreground"];
        self.program = crate::agent::process_label(fg);
        self.cwd = fg["cwd"].as_str().or(p["child"]["cwd"].as_str()).map(|d| {
            d.rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(d)
                .to_owned()
        });
    }

    fn name(&self) -> Option<String> {
        short_name(&self.title)
            .or_else(|| self.program.as_deref().and_then(short_name))
            .or_else(|| self.cwd.as_deref().and_then(short_name))
    }
}

/// Only follow a session with one window and one tiled terminal, so focus
/// changes and splits don't make its name jump between different projects.
fn single_terminal(view: &Value) -> Option<&str> {
    let [window] = view["windows"].as_array()?.as_slice() else {
        return None;
    };
    let [layer] = window["layers"].as_array()?.as_slice() else {
        return None;
    };
    let [block] = layer["blocks"].as_array()?.as_slice() else {
        return None;
    };
    (layer["kind"] == "tiled" && block["flavor"] == SHELL).then(|| block["block_id"].as_str())?
}

/// Whether `label` is the one Rex gives a window that has none: `Window `
/// and the last 8 hex digits of its ID, such as `Window 89abcdef`.
fn generated_label(window_id: &str, label: &str) -> bool {
    let tail = window_id
        .len()
        .checked_sub(8)
        .and_then(|at| window_id.get(at..));
    match (tail, label.strip_prefix("Window ")) {
        (Some(tail), Some(rest)) => {
            tail.chars().all(|c| c.is_ascii_hexdigit()) && rest.eq_ignore_ascii_case(tail)
        }
        _ => false,
    }
}

/// A title or program name fit for a tab: no control characters, trimmed,
/// at most `TAB_NAME_MAX` characters. None if nothing is left.
fn short_name(s: &str) -> Option<String> {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.chars().count() <= TAB_NAME_MAX {
        return Some(clean.to_owned());
    }
    let cut: String = clean.chars().take(TAB_NAME_MAX - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// The block that names a window's tab: its focused block, else the first
/// of its tiled layer.
fn name_block(window: &Value) -> Option<&Value> {
    let layers = window["layers"].as_array()?;
    let blocks = || {
        layers
            .iter()
            .flat_map(|l| l["blocks"].as_array().into_iter().flatten())
    };
    match window["focused_block_id"].as_str() {
        Some(id) => blocks().find(|b| b["block_id"] == id),
        None => layers
            .iter()
            .find(|l| l["kind"] == "tiled")
            .and_then(|l| l["blocks"].as_array()?.first()),
    }
}

/// What a Rex window should look like in Herdr.
struct Desired {
    window_id: String,
    label: String,
    root: Value,
    /// What `layout.export` gives for `root` (see `exported_shape`); a tab
    /// whose layout differs is rebuilt.
    layout: String,
    ratios: Vec<(Vec<bool>, f64)>,
    /// Blocks in the order their panes appear in `root`.
    blocks: Vec<String>,
    zoomed: Option<String>,
}

/// Oldest API revision checked to have `tiled_zoomed_block_id` (the Mac
/// runs 24; `dev` runs 17, which doesn't).
const TILED_ZOOM_SINCE: u64 = 24;

/// The block zoomed in a window's tiled layer, given that layer's blocks.
/// Older revisions have one zoom per window, `zoomed_block_id`, which can
/// be a floating block.
fn tiled_zoom(window: &Value, tiled: &HashMap<&str, &Value>, revision: u64) -> Option<String> {
    let key = if revision >= TILED_ZOOM_SINCE {
        "tiled_zoomed_block_id"
    } else {
        "zoomed_block_id"
    };
    window[key]
        .as_str()
        .filter(|b| tiled.contains_key(b))
        .map(str::to_owned)
}

/// What `layout.export` says a tab looks like.
struct Live {
    shape: String,
    ratios: Vec<(Vec<bool>, f64)>,
    /// Rex block ID → Herdr pane ID.
    panes: HashMap<String, String>,
    zoomed: bool,
    focused: Option<String>,
}

impl Live {
    fn of(layout: &Value) -> Self {
        let (mut shape, mut ratios) = (String::new(), Vec::new());
        exported_shape(&layout["root"], Vec::new(), &mut shape, &mut ratios);
        let mut panes = HashMap::new();
        pane_blocks(&layout["root"], &mut panes);
        Self {
            shape,
            ratios,
            panes,
            zoomed: layout["zoomed"].as_bool().unwrap_or(false),
            focused: layout["focused_pane_id"].as_str().map(str::to_owned),
        }
    }
}

pub struct Sync {
    rex: Control,
    herdr: Client,
    herdr_session: String,
    /// Herdr events, from the server whose IDs sync holds. Ends when that
    /// server stops; a new one numbers its workspaces, tabs and panes from
    /// the start again (see `restart_herdr`).
    herdr_events: Option<UnboundedReceiver<Value>>,
    /// How panes start `attach`.
    attach_cmd: Vec<String>,
    /// Whether a Herdr directory also names a directory on the Rex host.
    local_rex: bool,
    /// If not empty, mirror only sessions with these IDs, or labels or
    /// label globs (`rh-*`).
    only: Vec<String>,
    mirrors: Vec<Mirror>,
    /// Sessions whose workspace was closed in Herdr; not mirrored.
    hidden: Hidden,
    /// Herdr workspaces, tabs and panes sync closed or replaced, and when.
    /// Their close events are sync's own, never a person's (twoway).
    retired: Mutex<HashMap<String, Instant>>,
    /// Herdr panes whose process ended (`pane_exited`), and when: closing
    /// one never closes its block, whichever burst the close comes in.
    exited: Mutex<HashMap<String, Instant>>,
    /// Labels of workspaces sync is creating, and when: a `workspace_created`
    /// event with one of these labels is sync's own even if the call failed.
    creating: Mutex<Vec<(String, Instant)>>,
    /// Herdr changes reconcile has seen but no event has explained yet, by
    /// tab ID for its layout, `id#label` for labels and `id#gone` for a
    /// workspace or tab that went missing: when first seen or released,
    /// and whether twoway released it (restore Rex's state now).
    held: Mutex<HashMap<String, (Instant, bool)>>,
    /// The workspaces in the order sync last put them.
    workspace_order: Mutex<Vec<String>>,
    /// Rex window ID → how its tab's builds went.
    churn: Mutex<HashMap<String, Churn>>,
    /// (tab, label) of each `tab.rename` sync made, and when: its
    /// `tab_renamed` event is never a person's (twoway).
    tab_renames: Mutex<Vec<(String, String, Instant)>>,
    /// Block ID → the terminal that names a tab (`TerminalName`).
    terminal_names: HashMap<String, TerminalName>,
    /// When each session was last reconciled.
    reconciled_at: HashMap<String, Instant>,
    /// Sessions whose tab names changed within `NAME_EVERY` of their last
    /// reconcile: reconciled at the next `NAME_EVERY` tick.
    names_pending: BTreeSet<String>,
    /// The Rex client follows every session (`session.attach_all`). False
    /// after a reconnect that didn't resume it, until `heal` attaches again.
    following: bool,
}

pub async fn run(
    endpoint: &Endpoint,
    server_arg: Option<&str>,
    herdr_session: &str,
    only: Vec<String>,
    follow_cwd: Vec<String>,
) -> Result<()> {
    for id in &follow_cwd {
        if !id.strip_prefix("session:").is_some_and(|s| {
            s.split('-').map(str::len).eq([8, 4, 4, 4, 12])
                && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }) {
            anyhow::bail!("--follow-cwd needs a full Rex session ID, got {id:?}");
        }
    }
    let _lock = lock(herdr_session)?;
    let herdr = ensure_session(herdr_session).await?;
    // Survives dropped connections; Herdr keeps its state meanwhile.
    let (rex, mut events) = Control::connect_lasting(endpoint, "rex-herdr-cli sync").await?;
    let sessions = attach_all(&rex).await?;

    let mut sync = Sync::new(rex, herdr, server_arg, herdr_session, only)?;
    for s in sessions["sessions"].as_array().into_iter().flatten() {
        sync.add_session(s);
    }
    sync.start_herdr().await?;
    log(format!(
        "mirroring {} Rex session(s) from {endpoint} (API revision {}) into Herdr session {herdr_session:?}",
        sync.mirrors.len(),
        sync.rex.revision()
    ));

    let mut heal = tokio::time::interval(HEAL_EVERY);
    heal.tick().await;
    let mut hidden_poll = tokio::time::interval(HIDDEN_POLL);
    hidden_poll.tick().await;
    let mut names_tick = tokio::time::interval(NAME_EVERY);
    names_tick.tick().await;
    let mut restart_at = Instant::now();
    loop {
        // The Herdr subscription ended (the server stopped): no Herdr ID
        // sync holds can be trusted. Start over before anything else.
        if !sync.herdr_current() && Instant::now() >= restart_at {
            if let Err(e) = sync.restart_herdr().await {
                log(format!(
                    "Herdr session {herdr_session:?}: {e:#}; trying again"
                ));
                restart_at = Instant::now() + HIDDEN_POLL;
            }
            continue;
        }
        tokio::select! {
            // Herdr first: a person's change must reach Rex before a
            // reconcile, which would undo it in Herdr.
            biased;
            ev = next_herdr_event(&mut sync.herdr_events) => {
                if let Some(ev) = ev {
                    sync.herdr_burst(ev).await;
                }
            }
            ev = events.recv() => {
                let ev = match ev {
                    Some(Incoming::Event(ev)) => ev,
                    Some(Incoming::Lost) => {
                        log(format!("lost the connection to Rex at {endpoint}; reconnecting"));
                        continue;
                    }
                    Some(Incoming::Reconnected { resumed }) => {
                        sync.on_reconnect(resumed).await;
                        continue;
                    }
                    None => anyhow::bail!("Rex control connection closed"),
                };
                let mut dirty = BTreeSet::new();
                let mut reorder = sync.on_event(&ev, &mut dirty).await;
                // Gather the rest of a burst before touching Herdr.
                let pause = tokio::time::sleep(DEBOUNCE);
                tokio::pin!(pause);
                loop {
                    tokio::select! {
                        _ = &mut pause => break,
                        ev = events.recv() => match ev {
                            Some(Incoming::Event(ev)) => reorder |= sync.on_event(&ev, &mut dirty).await,
                            Some(Incoming::Lost) => {
                                log(format!("lost the connection to Rex at {endpoint}; reconnecting"));
                            }
                            Some(Incoming::Reconnected { resumed }) => sync.on_reconnect(resumed).await,
                            None => anyhow::bail!("Rex control connection closed"),
                        },
                    }
                }
                sync.drain_herdr().await;
                if !sync.herdr_current() {
                    continue; // the restart rebuilds everything
                }
                for sid in dirty {
                    sync.reconcile_logged(&sid).await;
                }
                if reorder {
                    sync.reorder_workspaces().await;
                }
            }
            _ = heal.tick() => {
                sync.drain_herdr().await;
                if sync.herdr_current() {
                    sync.heal().await;
                }
            }
            _ = hidden_poll.tick() => {
                if sync.herdr_current() {
                    sync.check_hidden().await;
                }
            }
            _ = names_tick.tick() => {
                if sync.names_pending.is_empty() && follow_cwd.is_empty() {
                    continue;
                }
                sync.drain_herdr().await;
                if sync.herdr_current() {
                    for sid in &follow_cwd {
                        if sync.mirrors.iter().any(|m| m.session_id == *sid && m.workspace_id.is_some())
                            && let Err(e) = sync.follow_directory(sid).await
                        {
                            log(format!("session {sid}: following cwd: {e:#}"));
                        }
                    }
                    for sid in std::mem::take(&mut sync.names_pending) {
                        sync.reconcile_logged(&sid).await;
                    }
                }
            }
        }
    }
}

/// Follow every session's events (`session.attach_all`); returns the
/// sessions. Scope `all` for terminals' `title_changed` and
/// `process_changed` block events, which name tabs (`TerminalName`).
async fn attach_all(rex: &Control) -> Result<Value> {
    Ok(rex
        .call("session.attach_all", json!({"event_scope": "all"}))
        .await?
        .payload)
}

/// Hold the lock that lets only one `sync` own a Herdr session: two would
/// close each other's workspaces as leftovers and take each other's changes
/// for a person's. Held until the process exits.
fn lock(herdr_session: &str) -> Result<std::fs::File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| std::path::PathBuf::from("/tmp"), Into::into)
        // Share the lock with pre-rename binaries during upgrades.
        .join("rex-herdr");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("sync-{herdr_session}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
            "another `rex-herdr-cli sync` owns Herdr session {herdr_session:?} ({} is locked); \
             stop the existing sync before starting another",
            path.display()
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// The next Herdr event, or None once when the subscription ends (the Herdr
/// server stopped). With no subscription this waits forever.
async fn next_herdr_event(rx: &mut Option<UnboundedReceiver<Value>>) -> Option<Value> {
    match rx {
        Some(r) => {
            let ev = r.recv().await;
            if ev.is_none() {
                log("Herdr event subscription ended".into());
                *rx = None;
            }
            ev
        }
        None => std::future::pending().await,
    }
}

/// The Herdr session, started if it isn't running. Herdr's own machine
/// connection (`ssh rex-local`, issue 018) also starts it when a Herdr client
/// connects, so wait briefly before starting it ourselves; whichever server
/// wins, the other starter finds it running.
async fn ensure_session(name: &str) -> Result<Client> {
    for attempt in 0..20 {
        if let Ok(c) = Client::session(name)
            && c.call("workspace.list", json!({})).await.is_ok()
        {
            return Ok(c);
        }
        if attempt == 3 {
            // A transient user unit: the server gets the graphical session's
            // environment and outlives `sync` restarts.
            log(format!("starting Herdr session {name}"));
            let status = std::process::Command::new("systemd-run")
                .args([
                    "--user",
                    "--collect",
                    "--quiet",
                    &format!("--unit=rex-herdr-herdr-{name}"),
                ])
                .args([
                    "--description",
                    &format!("Herdr session {name} for rex-herdr-cli"),
                ])
                .arg(herdr_bin())
                .args(["--session", name, "server"])
                .env_remove("HERDR_ENV")
                .env_remove("HERDR_PANE_ID")
                .env_remove("HERDR_SOCKET_PATH")
                .status();
            if let Err(e) = status {
                log(format!("systemd-run failed: {e}"));
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    anyhow::bail!("Herdr session {name} didn't start")
}

/// The `herdr` executable: from `PATH`, else the usual install places
/// (a systemd user unit's `PATH` often lacks `~/.local/bin`).
fn herdr_bin() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain([
            home.join(".local/bin"),
            "/usr/local/bin".into(),
            "/usr/bin".into(),
        ])
        .map(|d| d.join("herdr"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| "herdr".into())
}

/// How panes start `attach`; block arguments are appended. Panes take the
/// size only when focused or typed in (SPEC §7, `attach --own focus`).
fn attach_cmd(server_arg: Option<&str>) -> Result<Vec<String>> {
    let mut cmd = vec![std::env::current_exe()?.to_string_lossy().into_owned()];
    if let Some(s) = server_arg {
        cmd.extend(["-S".to_owned(), s.to_owned()]);
    }
    cmd.extend(["attach", "--own", "focus"].map(str::to_owned));
    Ok(cmd)
}

fn log(msg: String) {
    if debug() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        eprintln!(
            "{}.{:03} rex-herdr-cli sync: {msg}",
            t.as_secs() % 1000,
            t.subsec_millis()
        );
    } else {
        eprintln!("rex-herdr-cli sync: {msg}");
    }
}

/// `REX_HERDR_DEBUG` set: log every Herdr event, with times.
fn debug() -> bool {
    std::env::var_os("REX_HERDR_DEBUG").is_some()
}

impl Sync {
    fn new(
        rex: Control,
        herdr: Client,
        server_arg: Option<&str>,
        herdr_session: &str,
        only: Vec<String>,
    ) -> Result<Self> {
        Ok(Self {
            rex,
            herdr,
            herdr_session: herdr_session.to_owned(),
            herdr_events: None,
            attach_cmd: attach_cmd(server_arg)?,
            local_rex: server_arg.is_none_or(|s| s.starts_with("unix://")),
            only,
            mirrors: Vec::new(),
            hidden: Hidden::load(herdr_session)?,
            retired: Mutex::default(),
            exited: Mutex::default(),
            creating: Mutex::default(),
            held: Mutex::default(),
            workspace_order: Mutex::default(),
            churn: Mutex::default(),
            tab_renames: Mutex::default(),
            terminal_names: HashMap::new(),
            reconciled_at: HashMap::new(),
            names_pending: BTreeSet::new(),
            following: true,
        })
    }

    /// Build the projection in a Herdr session whose IDs sync doesn't hold,
    /// clean up old projections and idle shells, then subscribe to its events.
    async fn start_herdr(&mut self) -> Result<()> {
        let before = self.workspace_ids().await?;
        self.reconcile_all().await;
        // A native Herdr pane running a program can't be recovered from Rex.
        // Herdr also restores old bridge panes as bare shells after a server
        // restart, so only reap bridge panes or positively identified idle shells.
        let ours: BTreeSet<String> = self
            .mirrors
            .iter()
            .filter_map(|m| m.workspace_id.clone())
            .collect();
        for ws in before.iter().filter(|w| !ours.contains(*w)) {
            if !self.can_clean_workspace(ws).await.unwrap_or(false) {
                log(format!("leaving unmirrored Herdr workspace {ws} alone"));
                continue;
            }
            log(format!("closing leftover workspace {ws}"));
            self.retire(ws);
            let _ = self
                .herdr
                .call("workspace.close", json!({"workspace_id": ws}))
                .await;
        }
        self.reorder_workspaces().await;
        let rx = self
            .herdr
            .subscribe(twoway::EVENTS)
            .await
            .context("subscribing to Herdr events")?;
        self.herdr_events = Some(rx);
        Ok(())
    }

    async fn can_clean_workspace(&self, ws: &str) -> Result<bool> {
        let tabs = self.live_tabs(ws).await?;
        if tabs.is_empty() {
            return Ok(false);
        }
        for (tab, _) in tabs {
            let r = self
                .herdr
                .call("layout.export", json!({"tab_id": tab}))
                .await?;
            let mut shells = Vec::new();
            if !cleanup_panes(&r["layout"]["root"], &mut shells) {
                return Ok(false);
            }
            for pane in shells {
                let r = self
                    .herdr
                    .call("pane.process_info", json!({"pane_id": pane}))
                    .await?;
                let info = &r["process_info"];
                let Some(shell) = info["shell_pid"].as_u64().filter(|pid| *pid > 0) else {
                    return Ok(false);
                };
                if !info["foreground_processes"].as_array().is_some_and(
                    |p| matches!(p.as_slice(), [process] if process["pid"].as_u64() == Some(shell)),
                ) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Whether the Herdr IDs sync holds name what they did: the
    /// subscription to the server they came from is still open. Nothing is
    /// done in Rex or Herdr with them otherwise (review P0-1: a person
    /// closing pane `w1:p1` of a new server would close the block an old
    /// `w1:p1` showed).
    fn herdr_current(&self) -> bool {
        self.herdr_events.as_ref().is_some_and(|r| !r.is_closed())
    }

    /// The Herdr server sync knew stopped: forget every Herdr ID, wait for
    /// the session to run again (starting it if nothing else does), and
    /// start as on startup.
    async fn restart_herdr(&mut self) -> Result<()> {
        log("Herdr server changed: forgetting its IDs and rebuilding".into());
        self.herdr_events = None;
        for m in &mut self.mirrors {
            m.workspace_id = None;
            m.tabs.clear();
        }
        self.retired.lock().unwrap().clear();
        self.exited.lock().unwrap().clear();
        self.creating.lock().unwrap().clear();
        self.held.lock().unwrap().clear();
        self.workspace_order.lock().unwrap().clear();
        self.tab_renames.lock().unwrap().clear();
        self.herdr = ensure_session(&self.herdr_session).await?;
        self.start_herdr().await?;
        log(format!(
            "mirroring {} Rex session(s) into the new Herdr server",
            self.mirrors.len()
        ));
        Ok(())
    }

    /// Note that sync is about to close or replace a Herdr workspace, tab or
    /// pane, so its close event isn't taken for a person's.
    fn retire(&self, id: &str) {
        self.retired
            .lock()
            .unwrap()
            .insert(id.to_owned(), Instant::now());
    }

    fn is_retired(&self, id: &str) -> bool {
        self.retired.lock().unwrap().contains_key(id)
    }

    fn has_exited(&self, pane: &str) -> bool {
        self.exited.lock().unwrap().contains_key(pane)
    }

    fn prune_ledgers(&self) {
        self.retired
            .lock()
            .unwrap()
            .retain(|_, at| at.elapsed() < RETIRED_FOR);
        // An exited pane a mirrored tab still has stays marked until
        // reconcile replaces it (review finding 5).
        let mirrored: std::collections::HashSet<&str> = self
            .mirrors
            .iter()
            .flat_map(|m| m.tabs.iter().flat_map(|t| t.panes.values()))
            .map(String::as_str)
            .collect();
        self.exited
            .lock()
            .unwrap()
            .retain(|pane, at| mirrored.contains(pane.as_str()) || at.elapsed() < EXITED_FOR);
        self.churn.lock().unwrap().retain(|_, c| {
            c.built.elapsed() < RETIRED_FOR || c.wait_until.is_some_and(|w| w > Instant::now())
        });
        self.creating
            .lock()
            .unwrap()
            .retain(|(_, at)| at.elapsed() < CREATING_FOR);
        self.tab_renames
            .lock()
            .unwrap()
            .retain(|(_, _, at)| at.elapsed() < RENAMING_FOR);
        // Entries for tabs and workspaces that went away without reconcile
        // seeing them match again. Forgetting a live one costs at most
        // another `HOLD`.
        self.held
            .lock()
            .unwrap()
            .retain(|_, (at, _)| at.elapsed() < RETIRED_FOR);
    }

    /// Reconcile found Herdr differing from what sync last made, and not
    /// because Rex changed: probably a person's change whose events haven't
    /// been handled yet. True while reconcile should leave it alone: for
    /// `HOLD` from when it was first seen, unless twoway released it.
    fn hold(&self, id: &str) -> bool {
        let mut held = self.held.lock().unwrap();
        let (since, released) = held
            .entry(id.to_owned())
            .or_insert_with(|| (Instant::now(), false));
        !*released && since.elapsed() < HOLD
    }

    /// Restore Rex's state for `id` at the next reconcile: twoway knows
    /// the change isn't a person's (say an `attach` exited) or can't map it.
    fn release(&self, id: &str) {
        self.held
            .lock()
            .unwrap()
            .insert(id.to_owned(), (Instant::now(), true));
    }

    /// Herdr matches again.
    fn unhold(&self, id: &str) {
        self.held.lock().unwrap().remove(id);
    }

    async fn workspace_ids(&self) -> Result<Vec<String>> {
        let list = self.herdr.call("workspace.list", json!({})).await?;
        Ok(list["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| w["workspace_id"].as_str().map(str::to_owned))
            .collect())
    }

    /// The workspace's tabs in order, with their labels.
    async fn live_tabs(&self, workspace_id: &str) -> Result<Vec<(String, String)>> {
        let r = self
            .herdr
            .call("tab.list", json!({"workspace_id": workspace_id}))
            .await?;
        Ok(r["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                Some((
                    t["tab_id"].as_str()?.to_owned(),
                    t["label"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect())
    }

    /// Whether `--only` lets sync mirror this session.
    fn wanted(&self, id: &str, label: &str) -> bool {
        self.only.is_empty() || self.only.iter().any(|o| o == id || glob_match(o, label))
    }

    fn add_session(&mut self, s: &Value) {
        let id = s["session_id"].as_str().unwrap_or_default().to_owned();
        if id.is_empty() || self.mirrors.iter().any(|m| m.session_id == id) {
            return;
        }
        let label = s["label"].as_str().unwrap_or_default().to_owned();
        if !self.wanted(&id, &label) {
            return;
        }
        if self.hidden.contains(&id) {
            return;
        }
        self.mirrors.push(Mirror {
            session_id: id,
            label,
            workspace_id: None,
            tabs: Vec::new(),
        });
    }

    /// Note what an event changes. Returns true if session order changed.
    async fn on_event(&mut self, ev: &Value, dirty: &mut BTreeSet<String>) -> bool {
        let e = &ev["payload"];
        let p = &e["payload"];
        match e["type"].as_str().unwrap_or_default() {
            "session_created" => {
                self.add_session(&p["session"]);
                if let Some(id) = p["session"]["session_id"].as_str() {
                    dirty.insert(id.to_owned());
                }
                true
            }
            "session_destroyed" => {
                let id = p["session_id"]
                    .as_str()
                    .or_else(|| p["session"]["session_id"].as_str())
                    .unwrap_or_default();
                self.remove_session(id).await;
                dirty.remove(id);
                false
            }
            "session_moved" => true,
            "session_event" => {
                let Some(id) = p["session_id"]
                    .as_str()
                    .filter(|id| self.mirrors.iter().any(|m| m.session_id == *id))
                else {
                    return false;
                };
                let event = &p["event"];
                if event["type"] == "block_event" {
                    self.on_block_event(id, &event["payload"], dirty);
                } else {
                    dirty.insert(id.to_owned());
                }
                false
            }
            _ => false,
        }
    }

    /// A block event: reconcile the session if it renames a tab, at most
    /// once per `NAME_EVERY`.
    fn on_block_event(&mut self, session_id: &str, e: &Value, dirty: &mut BTreeSet<String>) {
        let Some(t) = e["block_id"]
            .as_str()
            .and_then(|b| self.terminal_names.get_mut(b))
        else {
            return;
        };
        let before = t.name();
        match e["name"].as_str() {
            Some("title_changed") => {
                t.title = e["payload"]["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            }
            Some("process_changed") => t.set_process(&e["payload"]),
            _ => return,
        }
        if t.name() == before {
            return;
        }
        if self
            .reconciled_at
            .get(session_id)
            .is_some_and(|at| at.elapsed() < NAME_EVERY)
        {
            self.names_pending.insert(session_id.to_owned());
        } else {
            dirty.insert(session_id.to_owned());
        }
    }

    async fn remove_session(&mut self, session_id: &str) {
        self.terminal_names
            .retain(|_, t| t.session_id != session_id);
        self.reconciled_at.remove(session_id);
        self.names_pending.remove(session_id);
        if let Some(i) = self.mirrors.iter().position(|m| m.session_id == session_id) {
            let m = self.mirrors.remove(i);
            log(format!("session {}: no longer mirrored", m.label));
            if let Some(ws) = m.workspace_id
                && self.herdr_current()
            {
                self.retire(&ws);
                let _ = self
                    .herdr
                    .call("workspace.close", json!({"workspace_id": ws}))
                    .await;
            }
        }
    }

    /// Repair drift that events don't cover: sessions whose created or
    /// destroyed event we missed (say an `event_dropped`), sessions hidden or
    /// unhidden, and tabs whose panes no longer match Rex (reconcile reads
    /// Herdr's layouts).
    async fn heal(&mut self) {
        self.prune_ledgers();
        // Read titles and programs again: block events may have been
        // dropped or lost while reconnecting.
        self.terminal_names.clear();
        if !self.following {
            match attach_all(&self.rex).await {
                Ok(_) => self.following = true,
                Err(e) => log(format!("following Rex sessions again: {e:#}")),
            }
        }
        if let Ok(list) = self.rex.call("session.list", json!({})).await {
            let sessions: Vec<&Value> = list.payload["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .collect();
            for s in &sessions {
                self.add_session(s);
            }
            let gone: Vec<String> = self
                .mirrors
                .iter()
                .map(|m| m.session_id.clone())
                .filter(|id| {
                    // Destroyed, hidden, or renamed out of `--only`.
                    let live = sessions.iter().find(|s| s["session_id"] == id.as_str());
                    self.hidden.contains(id)
                        || live.is_none_or(|s| {
                            !self.wanted(id, s["label"].as_str().unwrap_or_default())
                        })
                })
                .collect();
            for id in gone {
                self.remove_session(&id).await;
            }
            // A hidden session that Rex destroyed is gone for good.
            if let Err(e) = self
                .hidden
                .retain(|id| sessions.iter().any(|s| s["session_id"] == id))
            {
                log(format!("hidden sessions: {e:#}"));
            }
        }
        self.reconcile_all().await;
        self.reorder_workspaces().await;
    }

    /// The Rex connection came back. Events sent while away are lost, and
    /// a client Rex didn't keep follows no session: attach again, then
    /// repair the mirror as `heal` does. Herdr's state was kept.
    async fn on_reconnect(&mut self, resumed: bool) {
        log(format!("reconnected to Rex (client resumed: {resumed})"));
        if !resumed {
            self.following = false;
        }
        if self.herdr_current() {
            self.heal().await;
        }
    }

    /// Follow changes to the hidden-sessions file (`rex-herdr-cli unhide`).
    async fn check_hidden(&mut self) {
        if self.hidden.reload() {
            log("hidden sessions changed".into());
            self.heal().await;
        }
    }

    async fn reconcile_all(&mut self) {
        let ids: Vec<String> = self.mirrors.iter().map(|m| m.session_id.clone()).collect();
        for id in ids {
            self.reconcile_logged(&id).await;
        }
    }

    async fn reconcile_logged(&mut self, session_id: &str) {
        // A workspace or tab can vanish while we work on it: when the last
        // block of a window closes, its `attach` exits and Herdr closes the
        // empty tab, and the workspace with it. Re-read and try once more.
        for attempt in 0..2 {
            match self.reconcile(session_id).await {
                Ok(()) => return,
                Err(e) if attempt == 0 && vanished(&e) => continue,
                // Destroyed, and its event not handled yet (an exiting
                // `attach` can get here first).
                Err(e) if rex_code(&e) == Some("session_not_found") => {
                    return self.remove_session(session_id).await;
                }
                Err(e) => return log(format!("session {session_id}: {e:#}")),
            }
        }
    }

    /// Read the shell's cwd even while it runs a foreground program.
    async fn follow_directory(&self, sid: &str) -> Result<()> {
        let view = self
            .rex
            .call("session.view", json!({"session_id": sid}))
            .await?
            .payload;
        let Some(block) = single_terminal(&view) else {
            return Ok(());
        };
        let process = self
            .rex
            .block_call("com.superlogical.terminal.process", sid, block, json!({}))
            .await?;
        let Some(cwd) = process["child"]["cwd"].as_str() else {
            return Ok(());
        };
        let name = if process["home"] == cwd {
            Some("~".into())
        } else if cwd == "/" {
            Some("/".into())
        } else {
            std::path::Path::new(cwd)
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(short_name)
        };
        if let Some(name) = name
            && view["label"] != name.as_str()
            && self.herdr_current()
        {
            self.rex
                .call(
                    "session.set_label",
                    json!({"session_id": sid, "label": name}),
                )
                .await?;
        }
        Ok(())
    }

    /// Make the session's workspace match Rex's current view.
    async fn reconcile(&mut self, session_id: &str) -> Result<()> {
        let view = self
            .rex
            .call("session.view", json!({"session_id": session_id}))
            .await?
            .payload;
        let Some(i) = self.mirrors.iter().position(|m| m.session_id == session_id) else {
            return Ok(());
        };
        let label = view["label"].as_str().unwrap_or_default().to_owned();
        self.reconciled_at
            .insert(session_id.to_owned(), Instant::now());
        self.names_pending.remove(session_id);
        self.read_terminal_names(session_id, &view).await;
        let desired = self.desired(session_id, &view);

        // Which tabs does Herdr have in our workspace? Create the workspace
        // only if Herdr says it's gone: after a timeout or other error it may
        // still be there, and a second one would run duplicate panes.
        let ws = self.mirrors[i].workspace_id.clone();
        let live: Option<(String, Vec<(String, String)>)> = match &ws {
            Some(ws) => match self
                .herdr
                .call("workspace.get", json!({"workspace_id": ws}))
                .await
            {
                Ok(r) => Some((
                    r["workspace"]["label"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    self.live_tabs(ws).await?,
                )),
                Err(e) if vanished(&e) => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let (ws, live_tabs) = match (ws, live) {
            (Some(ws), Some((live_label, live_tabs))) => {
                self.unhold(&gone_key(&ws));
                // A label that differs though Rex's didn't change is a
                // person's rename on its way to Rex (twoway).
                let key = format!("{ws}#label");
                if live_label == label {
                    self.unhold(&key);
                } else if self.mirrors[i].label != label || !self.hold(&key) {
                    self.herdr
                        .call(
                            "workspace.rename",
                            json!({"workspace_id": ws, "label": label}),
                        )
                        .await?;
                }
                (ws, live_tabs)
            }
            // Gone without sync closing it: wait for the events that say
            // whether a person closed it (twoway hides the session).
            (Some(ws), None) if self.hold(&gone_key(&ws)) => return Ok(()),
            _ => {
                self.creating
                    .lock()
                    .unwrap()
                    .push((label.clone(), Instant::now()));
                let r = self
                    .herdr
                    .call("workspace.create", json!({"label": label}))
                    .await?;
                let ws = r["workspace"]["workspace_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                // The tab a new workspace starts with is closed below.
                if let Some(tab) = r["tab"]["tab_id"].as_str() {
                    self.retire(tab);
                }
                log(format!("session {label}: created workspace {ws}"));
                self.mirrors[i].tabs.clear();
                self.mirrors[i].workspace_id = Some(ws.clone());
                (ws, Vec::new())
            }
        };
        self.mirrors[i].label = label;

        let mut tabs = std::mem::take(&mut self.mirrors[i].tabs);
        let mut result = Vec::new();
        for (index, d) in desired.into_iter().enumerate() {
            let mut existing = tabs
                .iter()
                .position(|t| t.window_id == d.window_id)
                .map(|p| tabs.remove(p));
            let live_label = existing.as_ref().and_then(|t| {
                live_tabs
                    .iter()
                    .find(|(id, _)| *id == t.tab_id)
                    .map(|(_, l)| l.clone())
            });
            if let Some(t) = &existing
                && live_label.is_none()
            {
                // The window's tab is gone without sync closing it: wait
                // for the events that say whether a person closed it.
                if self.hold(&gone_key(&t.tab_id)) {
                    result.extend(existing);
                    continue;
                }
                self.unhold(&gone_key(&t.tab_id));
                existing = None;
            }
            match self
                .apply_tab(&ws, index, existing, live_label, d, &mut result)
                .await
            {
                Ok(()) => {}
                Err(e) if vanished(&e) => {
                    // Start over with what Herdr has now (see reconcile_logged).
                    result.append(&mut tabs);
                    self.mirrors[i].tabs = result;
                    return Err(e);
                }
                Err(e) => log(format!("workspace {ws}: {e:#}")),
            }
        }
        // Sync owns the workspace: close every tab that isn't a window's,
        // such as the tab a new workspace starts with, tabs of windows that
        // no longer exist and tabs a failed call created without our
        // knowing. Listed again: a rebuild replaces a tab with a new one.
        let live = match self.live_tabs(&ws).await {
            Ok(tabs) => tabs,
            Err(e) => {
                self.mirrors[i].tabs = result;
                return Err(e);
            }
        };
        for tab in stray_tabs(live.into_iter().map(|(id, _)| id), &result) {
            // A tab sync didn't make may be a person's new tab whose event
            // hasn't been handled yet (twoway turns it into a window).
            if !self.is_retired(&tab) && self.hold(&tab) {
                continue;
            }
            self.unhold(&tab);
            log(format!("workspace {ws}: closing tab {tab}"));
            self.retire(&tab);
            let _ = self.herdr.call("tab.close", json!({"tab_id": tab})).await;
        }
        self.mirrors[i].tabs = result;
        Ok(())
    }

    /// Make one tab match `d` and push its mirror to `out`. The mirror is
    /// pushed as soon as the tab exists, so a later failure can't leave a
    /// tab nobody tracks. `live_label` is the existing tab's label in Herdr.
    async fn apply_tab(
        &self,
        ws: &str,
        index: usize,
        mut existing: Option<TabMirror>,
        live_label: Option<String>,
        d: Desired,
        out: &mut Vec<TabMirror>,
    ) -> Result<()> {
        if let Some(mut t) = existing.take() {
            let live = match self
                .herdr
                .call("layout.export", json!({"tab_id": t.tab_id}))
                .await
            {
                Ok(r) => Some(Live::of(&r["layout"])),
                Err(e) if vanished(&e) => None,
                Err(e) => {
                    out.push(t);
                    return Err(e);
                }
            };
            match live {
                Some(live) if live.shape == d.layout => {
                    self.unhold(&t.tab_id);
                    if t.layout != d.layout {
                        // The tab changed shape without sync rebuilding it
                        // (a change made in Herdr that Rex followed), so
                        // Herdr's ratios are where to start from.
                        t.ratios = live.ratios.clone();
                        t.layout = d.layout.clone();
                    }
                    t.panes = live.panes.clone();
                    out.push(t);
                    let t = out.last_mut().expect("just pushed");
                    for ((path, want), (_, have)) in d.ratios.iter().zip(t.ratios.iter_mut()) {
                        if (*want - *have).abs() > 0.002 {
                            self.herdr
                                .call(
                                    "layout.set_split_ratio",
                                    json!({"tab_id": t.tab_id, "path": path, "ratio": want}),
                                )
                                .await?;
                            *have = *want;
                        }
                    }
                    // A label other than the one sync last set is a
                    // person's rename on its way to Rex (twoway), even if
                    // the name sync wants changed meanwhile (a title).
                    let key = format!("{}#label", t.tab_id);
                    if live_label.as_deref() == Some(d.label.as_str()) {
                        self.unhold(&key);
                    } else if live_label.as_deref() == Some(t.label.as_str()) || !self.hold(&key) {
                        self.tab_renames.lock().unwrap().push((
                            t.tab_id.clone(),
                            d.label.clone(),
                            Instant::now(),
                        ));
                        self.herdr
                            .call("tab.rename", json!({"tab_id": t.tab_id, "label": d.label}))
                            .await?;
                    }
                    t.label = d.label;
                    return self.apply_zoom(t, d.zoomed).await;
                }
                Some(live) if live.shape != t.layout && self.hold(&t.tab_id) => {
                    // Changed in Herdr, not by Rex: wait for its events.
                    out.push(t);
                    return Ok(());
                }
                Some(live) => {
                    self.unhold(&t.tab_id);
                    if !self.must_wait(&d.window_id, &d.layout) {
                        log(format!(
                            "tab {}: layout {}, want {}; rebuilding",
                            t.tab_id, live.shape, d.layout
                        ));
                    }
                    existing = Some(t);
                }
                None => {} // gone: create it again
            }
        }

        let mut d = d;
        let waiting = self.must_wait(&d.window_id, &d.layout);
        if waiting {
            if existing.is_some() {
                // Its last builds failed: leave the tab as it is for now;
                // heal builds it once the wait is over.
                out.extend(existing);
                return Ok(());
            }
            // Gone, its panes all exited: say why until the wait is over.
            d.root = placeholder(
                "The terminals of this Rex window exit right after starting; rex-herdr-cli tries again shortly.",
            );
            d.layout = "[?]".into();
            d.ratios.clear();
        }
        let mut params = json!({"tab_label": d.label, "root": d.root});
        match &existing {
            Some(t) => {
                params["tab_id"] = json!(t.tab_id);
                self.unhold(&t.tab_id);
                self.retire(&t.tab_id);
                for pane in t.panes.values() {
                    self.retire(pane);
                }
            }
            None => params["workspace_id"] = json!(ws),
        }
        let r = match self.herdr.call("layout.apply", params.clone()).await {
            Ok(r) => r,
            Err(e) if existing.is_some() && herdr_code(&e) == Some("tab_not_found") => {
                // The tab vanished in the meantime: create it instead.
                params.as_object_mut().map(|o| o.remove("tab_id"));
                params["workspace_id"] = json!(ws);
                self.herdr.call("layout.apply", params).await?
            }
            Err(e) => {
                // The tab may or may not have changed; keep tracking it so
                // the next reconcile applies the layout again.
                out.extend(existing);
                return Err(e);
            }
        };
        let live = Live::of(&r["layout"]);
        if !waiting {
            self.built(&d.window_id, &d.layout);
        }
        out.push(TabMirror {
            window_id: d.window_id,
            tab_id: r["layout"]["tab_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            label: d.label,
            layout: d.layout,
            ratios: d.ratios,
            panes: live.panes,
            zoomed: None,
        });
        let t = out.last_mut().expect("just pushed");
        // A new or replaced tab goes to the end; put it back in Rex's order.
        self.herdr
            .call(
                "tab.move",
                json!({"tab_id": t.tab_id, "insert_index": index}),
            )
            .await?;
        self.apply_zoom(t, d.zoomed).await
    }

    /// Note that sync just built `window`'s tab with `layout`.
    fn built(&self, window: &str, layout: &str) {
        if window.is_empty() {
            return; // a placeholder
        }
        let mut churn = self.churn.lock().unwrap();
        let c = churn.entry(window.to_owned()).or_insert_with(|| Churn {
            built: Instant::now(),
            layout: String::new(),
            quick_exits: 0,
            wait_until: None,
        });
        c.built = Instant::now();
        c.layout = layout.to_owned();
    }

    /// An `attach` in `window`'s tab exited. If that happens right after
    /// each build, wait longer and longer before building it again.
    fn attach_exited(&self, window: &str, tab: &str) {
        let mut churn = self.churn.lock().unwrap();
        let Some(c) = churn.get_mut(window) else {
            return;
        };
        if c.built.elapsed() >= QUICK_EXIT {
            c.quick_exits = 0;
            c.wait_until = None;
            return;
        }
        c.quick_exits += 1;
        if c.quick_exits >= CHURN_AFTER {
            let wait = churn_wait(c.quick_exits);
            c.wait_until = Some(Instant::now() + wait);
            log(format!(
                "tab {tab}: its attach exited right after the last {} builds; building it again in {}s",
                c.quick_exits,
                wait.as_secs()
            ));
        }
    }

    /// Whether building `layout` for `window` has to wait (`attach_exited`).
    fn must_wait(&self, window: &str, layout: &str) -> bool {
        self.churn
            .lock()
            .unwrap()
            .get(window)
            .is_some_and(|c| c.layout == layout && c.wait_until.is_some_and(|w| w > Instant::now()))
    }

    /// Zoom or unzoom the tab if Rex's zoom differs from what sync last
    /// set. Compared with sync's record, not Herdr, so a zoom a person
    /// changed in Herdr isn't undone before twoway sends it to Rex.
    async fn apply_zoom(&self, t: &mut TabMirror, zoomed: Option<String>) -> Result<()> {
        if t.zoomed != zoomed {
            let (block, mode) = match (&zoomed, &t.zoomed) {
                (Some(b), _) => (b, "on"),
                (None, Some(b)) => (b, "off"),
                (None, None) => unreachable!(),
            };
            if let Some(pane) = t.panes.get(block) {
                self.herdr
                    .call("pane.zoom", json!({"pane_id": pane, "mode": mode}))
                    .await?;
            }
            t.zoomed = zoomed;
        }
        Ok(())
    }

    /// Read the title and program of each terminal that names a tab in this
    /// view and isn't known yet (`TerminalName`), and forget the session's
    /// others.
    async fn read_terminal_names(&mut self, session_id: &str, view: &Value) {
        let mut naming = BTreeSet::new();
        for w in view["windows"].as_array().into_iter().flatten() {
            let id = w["window_id"].as_str().unwrap_or_default();
            if !generated_label(id, w["label"].as_str().unwrap_or_default()) {
                continue;
            }
            let Some(b) = name_block(w).filter(|b| b["creator_name"] == TERMINAL) else {
                continue;
            };
            let Some(block) = b["block_id"].as_str() else {
                continue;
            };
            naming.insert(block.to_owned());
            if self.terminal_names.contains_key(block) {
                continue;
            }
            let call = |method| self.rex.block_call(method, session_id, block, json!({}));
            // Not kept if unreadable: the next reconcile tries again.
            let Ok(title) = call("com.superlogical.terminal.title").await else {
                continue;
            };
            let mut t = TerminalName {
                session_id: session_id.to_owned(),
                title: title["title"].as_str().unwrap_or_default().to_owned(),
                program: None,
                cwd: None,
            };
            if let Ok(p) = call("com.superlogical.terminal.process").await {
                t.set_process(&p);
            }
            self.terminal_names.insert(block.to_owned(), t);
        }
        self.terminal_names
            .retain(|b, t| t.session_id != session_id || naming.contains(b));
    }

    /// The tab name of a window without a label of its own (`index` from
    /// 0): its focused terminal's title, program or directory, or its
    /// focused block's label if not a terminal, else its position.
    fn tab_name(&self, window: &Value, index: usize) -> String {
        name_block(window)
            .and_then(|b| {
                if b["creator_name"] == TERMINAL {
                    self.terminal_names
                        .get(b["block_id"].as_str()?)
                        .and_then(TerminalName::name)
                } else {
                    short_name(b["label"].as_str()?)
                }
            })
            .unwrap_or_else(|| (index + 1).to_string())
    }

    /// Tabs for each window of a view, in order.
    fn desired(&self, session_id: &str, view: &Value) -> Vec<Desired> {
        let mut out = Vec::new();
        for (index, w) in view["windows"].as_array().into_iter().flatten().enumerate() {
            // Floating layers aren't mirrored (SPEC §6); the first layer is the tiled one.
            let tiled = w["layers"]
                .as_array()
                .and_then(|l| l.iter().find(|l| l["kind"] == "tiled"));
            let blocks: HashMap<&str, &Value> = tiled
                .and_then(|l| l["blocks"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|b| Some((b["block_id"].as_str()?, b)))
                .collect();
            let window_id = w["window_id"].as_str().unwrap_or_default().to_owned();
            let mut label = w["label"].as_str().unwrap_or_default().to_owned();
            // A label set in Rex wins; Rex's default for none is no name.
            if generated_label(&window_id, &label) {
                label = self.tab_name(w, index);
            }
            let mut d = Desired {
                window_id,
                label,
                root: Value::Null,
                layout: String::new(),
                ratios: Vec::new(),
                blocks: Vec::new(),
                zoomed: tiled_zoom(w, &blocks, self.rex.revision()),
            };
            let layout = tiled.map(|l| &l["layout"]).unwrap_or(&Value::Null);
            d.root = self.node(session_id, layout, &blocks, Vec::new(), &mut d);
            exported_shape(&d.root, Vec::new(), &mut d.layout, &mut Vec::new());
            out.push(d);
        }
        if out.is_empty() {
            // A session with no windows still gets a workspace (SPEC open question 12).
            out.push(Desired {
                window_id: String::new(),
                label: "(no windows)".into(),
                root: placeholder("This Rex session has no windows."),
                layout: "[?]".into(),
                ratios: Vec::new(),
                blocks: Vec::new(),
                zoomed: None,
            });
        }
        out
    }

    fn node(
        &self,
        session_id: &str,
        n: &Value,
        blocks: &HashMap<&str, &Value>,
        path: Vec<bool>,
        d: &mut Desired,
    ) -> Value {
        if let Some(bid) = n["block_id"].as_str() {
            let b = blocks.get(bid);
            let creator = b
                .and_then(|b| b["creator_name"].as_str())
                .unwrap_or_default();
            let label = b.and_then(|b| b["label"].as_str()).unwrap_or_default();
            d.blocks.push(bid.to_owned());
            if creator == TERMINAL {
                let mut cmd = self.attach_cmd.clone();
                cmd.extend([session_id.to_owned(), bid.to_owned()]);
                return json!({"type": "pane", "label": label, "command": cmd});
            }
            // Not a terminal (SPEC open question 11).
            let mut p = placeholder(&format!(
                "{label}: a {creator} block, not a terminal. Open it in Rex.app."
            ));
            p["label"] = json!(label);
            return p;
        }
        let s = &n["split"];
        if !s.is_object() {
            return placeholder("Empty Rex window.");
        }
        let dir = if s["direction"] == "vertical" {
            "down"
        } else {
            "right"
        };
        let ratio = s["ratio"].as_f64().unwrap_or(0.5);
        d.ratios.push((path.clone(), ratio));
        let mut first_path = path.clone();
        first_path.push(false);
        let first = self.node(session_id, &s["before"], blocks, first_path, d);
        let mut second_path = path;
        second_path.push(true);
        let second = self.node(session_id, &s["after"], blocks, second_path, d);
        json!({"type": "split", "direction": dir, "ratio": ratio, "first": first, "second": second})
    }

    /// Put the workspaces in Rex's session order.
    async fn reorder_workspaces(&self) {
        // Rex's session order, from the server (session.move changes it).
        let Ok(list) = self.rex.call("session.list", json!({})).await else {
            return;
        };
        let want: Vec<String> = list.payload["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["session_id"].as_str())
            .filter_map(|sid| {
                self.mirrors
                    .iter()
                    .find(|m| m.session_id == sid)
                    .and_then(|m| m.workspace_id.clone())
            })
            .collect();
        let Ok(live) = self.workspace_ids().await else {
            return;
        };
        let live: Vec<String> = live.into_iter().filter(|w| want.contains(w)).collect();
        if live == want {
            self.unhold(ORDER_KEY);
            *self.workspace_order.lock().unwrap() = want;
            return;
        }
        // Workspaces sync had put in order that are now in another: a
        // person moved one, and twoway is about to tell Rex. New
        // workspaces don't count.
        let set = self.workspace_order.lock().unwrap().clone();
        let moved = live
            .iter()
            .filter(|w| set.contains(w))
            .ne(set.iter().filter(|w| live.contains(w)));
        if moved && self.hold(ORDER_KEY) {
            return;
        }
        self.unhold(ORDER_KEY);
        // Indexes count only mirrored workspaces, which are all the Herdr
        // session has.
        for (index, ws) in want.iter().enumerate() {
            let _ = self
                .herdr
                .call(
                    "workspace.move",
                    json!({"workspace_id": ws, "insert_index": index}),
                )
                .await;
        }
        *self.workspace_order.lock().unwrap() = want;
    }
}

/// How long to wait before building a tab again after `quick_exits` builds
/// in a row whose `attach` exited at once (at least `CHURN_AFTER`).
fn churn_wait(quick_exits: u32) -> Duration {
    let doublings = quick_exits.saturating_sub(CHURN_AFTER).min(16);
    (CHURN_FIRST_WAIT * 2u32.pow(doublings)).min(CHURN_MAX_WAIT)
}

/// Whether `label` matches `pattern`, where `*` stands for any run of
/// characters and `?` for one. Without either it must equal `pattern`.
fn glob_match(pattern: &str, label: &str) -> bool {
    let (p, l): (Vec<char>, Vec<char>) = (pattern.chars().collect(), label.chars().collect());
    // Where the last `*` was, and where in `label` it now matches up to.
    let (mut star, mut star_l) = (None, 0);
    let (mut i, mut j) = (0, 0);
    while j < l.len() {
        if i < p.len() && (p[i] == '?' || p[i] == l[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            star_l = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            star_l += 1;
            j = star_l;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The `Sync::hold` key for the order of workspaces.
const ORDER_KEY: &str = "#workspace-order";

/// The `Sync::hold` key for a workspace or tab that went missing.
fn gone_key(id: &str) -> String {
    format!("{id}#gone")
}

/// The code of a Rex error, if `e` is one.
fn rex_code(e: &anyhow::Error) -> Option<&str> {
    e.downcast_ref::<crate::control::RexError>()
        .map(|r| r.code.as_str())
}

/// The code of a Herdr error, if `e` is one.
fn herdr_code(e: &anyhow::Error) -> Option<&str> {
    e.downcast_ref::<crate::herdr::HerdrError>()
        .map(|h| h.code.as_str())
}

/// Herdr says the workspace or tab we targeted no longer exists. A tab
/// whose last pane just exited can still be listed while its layout is gone
/// (`layout_not_found`).
fn vanished(e: &anyhow::Error) -> bool {
    matches!(
        herdr_code(e),
        Some("workspace_not_found" | "tab_not_found" | "layout_not_found" | "invalid_target")
    )
}

/// Tabs Herdr has (`live`) that aren't any window's tab.
fn stray_tabs(live: impl Iterator<Item = String>, ours: &[TabMirror]) -> Vec<String> {
    live.filter(|t| !ours.iter().any(|o| o.tab_id == *t))
        .collect()
}

/// A pane that shows a message and stays open.
fn placeholder(message: &str) -> Value {
    json!({"type": "pane", "command": ["sh", "-c", "printf '\\033[2m%s\\033[0m\\n' \"$1\"; exec tail -f /dev/null", "rex-herdr-cli", message]})
}

/// The Rex block a layout pane shows: the last `block:` argument of its
/// `attach` command.
fn pane_block(n: &Value) -> Option<&str> {
    n["command"]
        .as_array()?
        .iter()
        .rev()
        .filter_map(Value::as_str)
        .find(|a| a.starts_with("block:"))
}

/// Collect default shells that need checking. Any other native command
/// (or an unknown layout) makes the workspace unsafe to clean up.
fn cleanup_panes<'a>(n: &'a Value, shells: &mut Vec<&'a str>) -> bool {
    match n["type"].as_str() {
        Some("split") => cleanup_panes(&n["first"], shells) && cleanup_panes(&n["second"], shells),
        Some("pane") => {
            let cmd = &n["command"];
            let bridge_bin = cmd[0]
                .as_str()
                .and_then(|p| std::path::Path::new(p).file_name());
            let attach = bridge_bin
                .is_some_and(|name| name == "rex-herdr-cli" || name == "rex-herdr")
                && cmd
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "attach"))
                && pane_block(n).is_some();
            if attach || cmd == &placeholder(cmd[4].as_str().unwrap_or_default())["command"] {
                return true;
            }
            if (cmd.is_null() || cmd.as_array().is_some_and(Vec::is_empty))
                && let Some(pane) = n["pane_id"].as_str()
            {
                shells.push(pane);
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Rex block → Herdr pane, for every `attach` pane in a layout.
fn pane_blocks(n: &Value, out: &mut HashMap<String, String>) {
    if n["type"] == "pane" {
        if let (Some(block), Some(pane)) = (pane_block(n), n["pane_id"].as_str()) {
            out.insert(block.to_owned(), pane.to_owned());
        }
    } else if n["type"] == "split" {
        pane_blocks(&n["first"], out);
        pane_blocks(&n["second"], out);
    }
}

/// `rex-herdr-cli verify`: compare what Herdr shows with Rex's current views.
/// Prints each difference and returns how many there were.
pub async fn verify(
    endpoint: &Endpoint,
    server_arg: Option<&str>,
    herdr_session: &str,
    only: Vec<String>,
) -> Result<usize> {
    let herdr = Client::session(herdr_session)?;
    let (rex, _events) = Control::connect(endpoint, "rex-herdr-cli verify").await?;
    let sessions = rex
        .call("session.attach_all", json!({"event_scope": "session"}))
        .await?
        .payload;
    // Hidden sessions (twoway) aren't mirrored, so they aren't checked.
    let mut sync = Sync::new(rex, herdr, server_arg, herdr_session, only)?;
    for s in sessions["sessions"].as_array().into_iter().flatten() {
        sync.add_session(s);
    }

    let workspaces = sync.herdr.call("workspace.list", json!({})).await?;
    let mut problems = 0;
    let mut problem = |msg: String| {
        println!("DIFF  {msg}");
        problems += 1;
    };
    let ids: Vec<String> = sync.mirrors.iter().map(|m| m.session_id.clone()).collect();
    for sid in &ids {
        let view = sync
            .rex
            .call("session.view", json!({"session_id": sid}))
            .await?
            .payload;
        // Tabs of windows without a label are named as sync names them,
        // from the terminal's title or program now.
        sync.read_terminal_names(sid, &view).await;
        let label = view["label"].as_str().unwrap_or_default();
        let ws: Vec<&Value> = workspaces["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["label"] == label)
            .collect();
        let [ws] = ws[..] else {
            problem(format!(
                "session {label}: {} Herdr workspaces with that label, want 1",
                ws.len()
            ));
            continue;
        };
        let tabs = sync
            .herdr
            .call("tab.list", json!({"workspace_id": ws["workspace_id"]}))
            .await?;
        let tabs: Vec<&Value> = tabs["tabs"].as_array().into_iter().flatten().collect();
        let desired = sync.desired(sid, &view);
        if tabs.len() != desired.len() {
            problem(format!(
                "session {label}: {} tabs, want {}",
                tabs.len(),
                desired.len()
            ));
        }
        for (i, (d, tab)) in desired.iter().zip(&tabs).enumerate() {
            let where_ = format!("session {label}, tab {} {:?}", i + 1, d.label);
            if tab["label"] != d.label.as_str() {
                problem(format!("{where_}: Herdr label {}", tab["label"]));
            }
            let layout = sync
                .herdr
                .call("layout.export", json!({"tab_id": tab["tab_id"]}))
                .await?;
            let layout = &layout["layout"];
            let (mut shape, mut ratios) = (String::new(), Vec::new());
            exported_shape(&layout["root"], Vec::new(), &mut shape, &mut ratios);
            if d.blocks.is_empty() {
                // Placeholder tab: only its existence matters.
                continue;
            }
            if shape != d.layout {
                problem(format!("{where_}: layout {shape}, want {}", d.layout));
                continue;
            }
            for ((path, want), (_, have)) in d.ratios.iter().zip(&ratios) {
                if (want - have).abs() > 0.01 {
                    problem(format!(
                        "{where_}: split {path:?} ratio {have:.2}, want {want:.2}"
                    ));
                }
            }
            if layout["zoomed"].as_bool().unwrap_or(false) != d.zoomed.is_some() {
                problem(format!(
                    "{where_}: zoomed {}, want {}",
                    layout["zoomed"],
                    d.zoomed.is_some()
                ));
            }
        }
    }
    println!(
        "{} session(s) checked, {problems} difference(s)",
        sync.mirrors.len()
    );
    Ok(problems)
}

/// A layout's split tree as a string, such as `(right [block:a] [?])`, and
/// its ratios by path (`false` = first, `true` = second). Works on what
/// `layout.export` gives and on the roots sync sends to `layout.apply`.
/// Panes are identified by the block ID at the end of their `attach`
/// command; any other pane is `[?]`.
fn exported_shape(
    n: &Value,
    path: Vec<bool>,
    shape: &mut String,
    ratios: &mut Vec<(Vec<bool>, f64)>,
) {
    if n["type"] == "pane" {
        shape.push_str(&format!("[{}]", pane_block(n).unwrap_or("?")));
        return;
    }
    let dir = n["direction"].as_str().unwrap_or("?");
    ratios.push((path.clone(), n["ratio"].as_f64().unwrap_or(0.0)));
    shape.push_str(&format!("({dir} "));
    let mut first = path.clone();
    first.push(false);
    exported_shape(&n["first"], first, shape, ratios);
    shape.push(' ');
    let mut second = path;
    second.push(true);
    exported_shape(&n["second"], second, shape, ratios);
    shape.push(')');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str) -> TabMirror {
        TabMirror {
            window_id: String::new(),
            tab_id: id.into(),
            label: String::new(),
            layout: String::new(),
            ratios: Vec::new(),
            panes: HashMap::new(),
            zoomed: None,
        }
    }

    #[test]
    fn tiled_zoom_by_revision() {
        let b = json!({});
        let tiled: HashMap<&str, &Value> = [("block:t", &b)].into();
        let w = json!({"zoomed_block_id": "block:t", "tiled_zoomed_block_id": "block:t"});
        assert_eq!(tiled_zoom(&w, &tiled, 29).as_deref(), Some("block:t"));
        // Revision 17: one zoom per window.
        let w = json!({"zoomed_block_id": "block:t"});
        assert_eq!(tiled_zoom(&w, &tiled, 17).as_deref(), Some("block:t"));
        assert_eq!(tiled_zoom(&w, &tiled, 29), None);
        // A zoomed floating block isn't the tiled layer's zoom.
        let w = json!({"zoomed_block_id": "block:f"});
        assert_eq!(tiled_zoom(&w, &tiled, 17), None);
    }

    #[test]
    fn generated_window_labels() {
        let id = "window:01a20000-0000-7000-8000-00001a2b3c4d";
        assert!(generated_label(id, "Window 1a2b3c4d"));
        assert!(!generated_label(id, "Window 1a2b3c4e"));
        assert!(!generated_label(id, "Shell"));
        assert!(!generated_label(id, "Window "));
        assert!(!generated_label("", "Window "));
        assert!(!generated_label("window:x", "Window window:x"));
    }

    #[test]
    fn short_tab_names() {
        assert_eq!(short_name("  π - brain ").as_deref(), Some("π - brain"));
        assert_eq!(short_name("a\x07b\x1bc").as_deref(), Some("abc"));
        assert_eq!(short_name(" \t\n"), None);
        let long = short_name(&"x".repeat(40)).unwrap();
        assert_eq!(long.chars().count(), TAB_NAME_MAX);
        assert!(long.ends_with('…'));
        assert_eq!(short_name(&"y".repeat(32)).unwrap(), "y".repeat(32));
    }

    #[test]
    fn terminal_name_order() {
        let mut t = TerminalName {
            session_id: String::new(),
            title: String::new(),
            program: None,
            cwd: None,
        };
        assert_eq!(t.name(), None);
        t.set_process(
            &json!({"foreground": null, "child": {"pid": 1, "name": "zsh", "cwd": "/home/x/src/"}}),
        );
        assert_eq!(t.name().as_deref(), Some("src"));
        t.set_process(
            &json!({"foreground": {"pid": 2, "name": "bash", "argv0": "-bash", "cwd": "/tmp"}}),
        );
        assert_eq!(t.name().as_deref(), Some("bash"));
        t.title = "my-title".into();
        assert_eq!(t.name().as_deref(), Some("my-title"));
    }

    #[test]
    fn the_focused_block_names_a_tab() {
        let a = json!({"block_id": "block:a", "label": "a"});
        let f = json!({"block_id": "block:f", "label": "f"});
        let w = json!({"focused_block_id": "block:f", "layers": [
            {"kind": "tiled", "blocks": [a]}, {"kind": "floating", "blocks": [f]}]});
        assert_eq!(name_block(&w).unwrap()["label"], "f");
        let w = json!({"layers": [{"kind": "tiled", "blocks": [a]}]});
        assert_eq!(name_block(&w).unwrap()["label"], "a");
        assert!(name_block(&json!({"layers": [{"kind": "tiled", "blocks": []}]})).is_none());
    }

    #[test]
    fn only_globs() {
        assert!(glob_match("rh-*", "rh-m4-123"));
        assert!(glob_match("rh-*", "rh-"));
        assert!(!glob_match("rh-*", "work"));
        assert!(!glob_match("rh-*", "xrh-1"));
        assert!(glob_match("work", "work"));
        assert!(!glob_match("work", "work2"));
        assert!(glob_match("*-test", "rex-herdr-cli-test"));
        assert!(glob_match("a?c*", "abcdef"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "a-b-x-c"));
    }

    #[test]
    fn churn_waits_grow_to_five_minutes() {
        assert_eq!(churn_wait(3), Duration::from_secs(10));
        assert_eq!(churn_wait(4), Duration::from_secs(20));
        assert_eq!(churn_wait(7), Duration::from_secs(160));
        assert_eq!(churn_wait(8), Duration::from_secs(300));
        assert_eq!(churn_wait(100), Duration::from_secs(300));
    }

    #[test]
    fn stray_tabs_are_the_untracked_ones() {
        let live = ["w1:t1", "w1:t2", "w1:t3"].map(String::from).into_iter();
        assert_eq!(stray_tabs(live, &[tab("w1:t2")]), ["w1:t1", "w1:t3"]);
        assert!(stray_tabs(std::iter::empty(), &[tab("w1:t2")]).is_empty());
    }

    #[test]
    fn expected_layout_from_the_root_sync_sends() {
        let pane = json!({"type": "pane", "label": "a", "command": ["rex-herdr-cli", "attach", "--own", "focus", "session:1", "block:a"]});
        let root = json!({"type": "split", "direction": "right", "ratio": 0.5, "first": pane, "second": placeholder("not a terminal")});
        let mut shape = String::new();
        exported_shape(&root, Vec::new(), &mut shape, &mut Vec::new());
        assert_eq!(shape, "(right [block:a] [?])");
    }
}
