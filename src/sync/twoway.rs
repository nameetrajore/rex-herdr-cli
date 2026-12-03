//! M3: changes a person makes in Herdr become Rex calls (docs/SPEC.md §2,
//! §5). Herdr is then changed only by the reconcile that follows, like for
//! any other Rex change.
//!
//! Herdr events say nothing about who caused them, and sync's own changes
//! (rebuilds, closing strays, renames) and `attach` exiting on its own give
//! the same events as a person's. Measured on Herdr 0.9.5:
//!
//! - a person or API closing a pane: `pane_closed` (if it was the
//!   workspace's last pane, `workspace_closed` first);
//! - a pane's process ending for any reason (Rex closed the block, `attach`
//!   failed or was killed): `pane_exited`, never `pane_closed`;
//! - closing a tab: `tab_closed` only (if it was the workspace's last tab,
//!   `workspace_closed` first), no `pane_closed`;
//! - closing a workspace: `workspace_closed` only;
//! - `layout.apply` replacing a tab: `tab_created` (new ID), `tab_closed`
//!   (old ID), no `pane_closed`;
//! - a tab or workspace that empties because its panes closed or exited
//!   goes without any event;
//! - the Herdr server stopping: no events, the subscription just ends.
//!
//! So a close is acted on only if it is for a pane, tab or workspace sync
//! currently mirrors, sync didn't close or replace it itself (`retired`),
//! no pane involved exited (in the last minute, or since and not yet
//! replaced by reconcile: `exited`), and Herdr
//! confirms it's gone. Anything else
//! that doesn't map to a Rex call is left to reconcile, which restores
//! Rex's layout. A missed action is acceptable; a wrongly closed block isn't.

use super::*;
use std::collections::HashSet;

/// The Herdr events sync acts on.
pub(super) const EVENTS: &[&str] = &[
    "workspace.created",
    "workspace.closed",
    "workspace.renamed",
    "workspace.moved",
    "workspace.reordered",
    "tab.created",
    "tab.closed",
    "tab.renamed",
    "tab.moved",
    "pane.created",
    "pane.closed",
    "pane.moved",
    "pane.exited",
    "layout.updated",
];

/// A burst of Herdr events ends after this long without one.
const QUIET: Duration = Duration::from_millis(150);
/// Act on a burst after at most this long, such as while a border is dragged.
const MAX_BURST: Duration = Duration::from_secs(1);
/// A ratio that differs from what sync knows by more than this was changed
/// in Herdr.
const RATIO_MOVED: f64 = 0.005;

/// What one burst of Herdr events says happened.
#[derive(Default)]
struct Burst {
    /// Panes whose process ended.
    exited: HashSet<String>,
    /// (pane, workspace)
    closed_panes: Vec<(String, String)>,
    /// (tab, workspace)
    closed_tabs: Vec<(String, String)>,
    closed_workspaces: Vec<String>,
    created_workspaces: Vec<String>,
    /// (tab, workspace)
    created_tabs: Vec<(String, String)>,
    /// Tabs whose layout may have changed.
    touched_tabs: BTreeSet<String>,
    /// (tab, label)
    renamed_tabs: Vec<(String, String)>,
    /// (workspace, label)
    renamed_workspaces: Vec<(String, String)>,
    /// (workspace, tab)
    moved_tabs: Vec<(String, String)>,
    /// Workspaces moved, when the event names one.
    moved_workspaces: Vec<Option<String>>,
    /// `pane_moved` payloads.
    moved_panes: Vec<Value>,
    /// Tabs and workspaces a pane move created.
    created_by_move: HashSet<String>,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

impl Burst {
    fn add(&mut self, ev: &Value) {
        let d = &ev["data"];
        match ev["event"].as_str().unwrap_or_default() {
            "pane_exited" => {
                self.exited.insert(s(&d["pane_id"]));
            }
            "pane_closed" => self
                .closed_panes
                .push((s(&d["pane_id"]), s(&d["workspace_id"]))),
            "tab_closed" => self
                .closed_tabs
                .push((s(&d["tab_id"]), s(&d["workspace_id"]))),
            "workspace_closed" => self.closed_workspaces.push(s(&d["workspace_id"])),
            "workspace_created" => self
                .created_workspaces
                .push(s(&d["workspace"]["workspace_id"])),
            "tab_created" => self
                .created_tabs
                .push((s(&d["tab"]["tab_id"]), s(&d["tab"]["workspace_id"]))),
            "pane_created" => {
                self.touched_tabs.insert(s(&d["pane"]["tab_id"]));
            }
            "layout_updated" => {
                self.touched_tabs.insert(s(&d["layout"]["tab_id"]));
            }
            "pane_moved" => {
                self.touched_tabs.insert(s(&d["pane"]["tab_id"]));
                self.touched_tabs.insert(s(&d["previous_tab_id"]));
                if let Some(t) = d["created_tab"]["tab_id"].as_str() {
                    self.created_by_move.insert(t.to_owned());
                }
                if let Some(w) = d["created_workspace"]["workspace_id"].as_str() {
                    self.created_by_move.insert(w.to_owned());
                }
                self.moved_panes.push(d.clone());
            }
            "tab_renamed" => self.renamed_tabs.push((s(&d["tab_id"]), s(&d["label"]))),
            "workspace_renamed" => self
                .renamed_workspaces
                .push((s(&d["workspace_id"]), s(&d["label"]))),
            "tab_moved" => self
                .moved_tabs
                .push((s(&d["workspace_id"]), s(&d["tab_id"]))),
            "workspace_moved" => self
                .moved_workspaces
                .push(d["workspace_id"].as_str().map(str::to_owned)),
            "workspace_reordered" => self.moved_workspaces.push(None),
            _ => {}
        }
    }
}

/// The node of a layout tree whose child is pane `pane`, and whether that
/// child is the second one.
fn parent_of<'a>(n: &'a Value, pane: &str) -> Option<(&'a Value, bool)> {
    if n["type"] != "split" {
        return None;
    }
    for (child, second) in [(&n["first"], false), (&n["second"], true)] {
        if child["type"] == "pane" && child["pane_id"] == pane {
            return Some((n, second));
        }
        if let Some(found) = parent_of(child, pane) {
            return Some(found);
        }
    }
    None
}

/// The node at `path` (`false` = first, `true` = second).
fn node_at<'a>(mut n: &'a Value, path: &[bool]) -> &'a Value {
    for second in path {
        n = &n[if *second { "second" } else { "first" }];
    }
    n
}

/// The first `attach` pane's block under `n`.
fn first_block(n: &Value) -> Option<&str> {
    if n["type"] == "pane" {
        return pane_block(n);
    }
    first_block(&n["first"]).or_else(|| first_block(&n["second"]))
}

/// Panes started without a command: shells Herdr made for a split or new
/// tab. Sync's panes always have one.
fn shell_panes(n: &Value, out: &mut Vec<String>) {
    if n["type"] == "pane" {
        if n["command"].as_array().is_none_or(Vec::is_empty) {
            out.push(s(&n["pane_id"]));
        }
    } else if n["type"] == "split" {
        shell_panes(&n["first"], out);
        shell_panes(&n["second"], out);
    }
}

/// Where a pane sits beside its sibling, as Rex's `new_split`/`move_block`
/// want it: (anchor block, direction, side, ratio). None if the sibling
/// isn't a single `attach` pane.
fn placement(root: &Value, pane: &str) -> Option<(String, &'static str, &'static str, f64)> {
    let (parent, second) = parent_of(root, pane)?;
    let sibling = &parent[if second { "first" } else { "second" }];
    if sibling["type"] != "pane" {
        return None;
    }
    let anchor = pane_block(sibling)?.to_owned();
    let direction = if parent["direction"] == "down" {
        "vertical"
    } else {
        "horizontal"
    };
    let side = if second { "after" } else { "before" };
    let ratio = parent["ratio"].as_f64().unwrap_or(0.5).clamp(0.05, 0.95);
    Some((anchor, direction, side, ratio))
}

/// The leaves of a shape string (`exported_shape`), in order, and the shape
/// with them left out.
fn leaves(shape: &str) -> (Vec<&str>, String) {
    let (mut out, mut skeleton) = (Vec::new(), String::new());
    let mut rest = shape;
    while let Some(start) = rest.find('[') {
        skeleton.push_str(&rest[..=start]);
        let end = rest[start..].find(']').map_or(rest.len(), |e| start + e);
        out.push(&rest[start + 1..end]);
        rest = &rest[end..];
    }
    skeleton.push_str(rest);
    (out, skeleton)
}

/// If `live` is `expected` with two blocks swapped, those two blocks.
fn swapped(expected: &str, live: &str) -> Option<(String, String)> {
    let (want, want_skeleton) = leaves(expected);
    let (have, have_skeleton) = leaves(live);
    if want_skeleton != have_skeleton || want.len() != have.len() {
        return None;
    }
    let diff: Vec<usize> = (0..want.len()).filter(|i| want[*i] != have[*i]).collect();
    let [a, b] = diff[..] else { return None };
    (want[a] == have[b]
        && want[b] == have[a]
        && want[a].starts_with("block:")
        && want[b].starts_with("block:"))
    .then(|| (want[a].to_owned(), want[b].to_owned()))
}

/// Whether Herdr still has something: Some(false) only when Herdr says it's
/// gone, None when it can't tell (an error, the server stopping).
fn exists(r: Result<Value>) -> Option<bool> {
    match r {
        Ok(_) => Some(true),
        Err(e) if vanished(&e) || matches!(herdr_code(&e), Some(c) if c.ends_with("not_found")) => {
            Some(false)
        }
        Err(_) => None,
    }
}

impl Sync {
    /// Gather a burst of Herdr events starting with `first` and act on it.
    /// A burst cut short by the subscription ending is dropped: the server
    /// stopping isn't a person closing things.
    pub(super) async fn herdr_burst(&mut self, first: Value) {
        let mut burst = vec![first];
        let deadline = Instant::now() + MAX_BURST;
        while let Some(r) = self.herdr_events.as_mut() {
            tokio::select! {
                _ = tokio::time::sleep(QUIET) => break,
                ev = r.recv() => match ev {
                    Some(ev) => burst.push(ev),
                    None => {
                        log("Herdr event subscription ended; ignoring the last events".into());
                        self.herdr_events = None;
                        return;
                    }
                },
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        if !self.herdr_current() {
            log("Herdr event subscription ended; ignoring the last events".into());
            return;
        }
        self.on_herdr_events(&burst).await;
    }

    /// Act on Herdr events already waiting, before a reconcile would undo
    /// them in Herdr.
    pub(super) async fn drain_herdr(&mut self) {
        while let Some(first) = self.herdr_events.as_mut().and_then(|r| r.try_recv().ok()) {
            self.herdr_burst(first).await;
        }
    }

    /// Make a Rex call for a change seen in Herdr, unless the Herdr
    /// subscription has ended since: the change's IDs may then name
    /// something else (`Sync::herdr_current`).
    async fn act(&self, method: &str, params: Value) -> Result<crate::control::Reply> {
        if !self.herdr_current() {
            anyhow::bail!("Herdr server stopped; not acting on its old events");
        }
        self.rex.call(method, params).await
    }

    fn find_workspace(&self, ws: &str) -> Option<usize> {
        self.mirrors
            .iter()
            .position(|m| m.workspace_id.as_deref() == Some(ws))
    }

    fn find_tab(&self, tab: &str) -> Option<(usize, usize)> {
        self.mirrors
            .iter()
            .enumerate()
            .find_map(|(i, m)| m.tabs.iter().position(|t| t.tab_id == tab).map(|j| (i, j)))
    }

    /// The mirror, tab and Rex block of a Herdr pane.
    fn find_pane(&self, pane: &str) -> Option<(usize, usize, String)> {
        self.mirrors.iter().enumerate().find_map(|(i, m)| {
            m.tabs.iter().enumerate().find_map(|(j, t)| {
                t.panes
                    .iter()
                    .find(|(_, p)| p.as_str() == pane)
                    .map(|(b, _)| (i, j, b.clone()))
            })
        })
    }

    async fn on_herdr_events(&mut self, events: &[Value]) {
        self.prune_ledgers();
        let mut b = Burst::default();
        for ev in events {
            if debug() {
                log(format!("herdr event {ev}"));
            }
            b.add(ev);
        }
        // Remembered across bursts: its `pane_closed` may come in a later
        // one, and that close is never a person's.
        for pane in &b.exited {
            self.exited
                .lock()
                .unwrap()
                .insert(pane.clone(), Instant::now());
        }
        let mut dirty = BTreeSet::new();
        // A pane whose process ended isn't a person's doing: put Rex's
        // layout back now (an `attach` failed or was killed), or follow Rex
        // (it closed the block). A tab or workspace whose panes all exited
        // closes silently; recreate it now too. One that still has panes
        // and goes missing was closed by a person, so it stays held until
        // its close event comes.
        let mut exited_tabs = HashSet::new();
        for pane in &b.exited {
            if let Some((i, j, _)) = self.find_pane(pane) {
                let m = &self.mirrors[i];
                let t = &m.tabs[j];
                if exited_tabs.insert(t.tab_id.clone()) {
                    self.attach_exited(&t.window_id, &t.tab_id);
                }
                self.release(&t.tab_id);
                if t.panes.values().all(|p| self.has_exited(p)) {
                    self.release(&gone_key(&t.tab_id));
                }
                if let Some(ws) = &m.workspace_id
                    && m.tabs
                        .iter()
                        .flat_map(|t| t.panes.values())
                        .all(|p| self.has_exited(p))
                {
                    self.release(&gone_key(ws));
                }
                dirty.insert(m.session_id.clone());
            }
        }
        // Tabs whose layout change an action below accounts for.
        let mut explained = HashSet::new();
        self.closes(&b, &mut dirty, &mut explained).await;
        let mut reorder = self.creations(&b, &mut dirty).await;
        self.pane_moves(&b, &mut dirty, &mut explained).await;
        for tab in &b.touched_tabs {
            if !explained.contains(tab) {
                self.inspect_tab(tab, &mut dirty).await;
            }
        }
        self.renames(&b, &mut dirty).await;
        self.tab_order(&b, &mut dirty).await;
        reorder |= self.workspace_order(&b).await;
        if !self.herdr_current() {
            return; // the restart rebuilds everything
        }
        for sid in dirty {
            self.reconcile_logged(&sid).await;
        }
        if reorder {
            self.reorder_workspaces().await;
        }
    }

    /// Closed workspaces, tabs and panes.
    async fn closes(
        &mut self,
        b: &Burst,
        dirty: &mut BTreeSet<String>,
        explained: &mut HashSet<String>,
    ) {
        for ws in &b.closed_workspaces {
            if self.is_retired(ws) {
                continue;
            }
            let Some(i) = self.find_workspace(ws) else {
                continue;
            };
            // Closing a workspace's last tab or pane closes the workspace
            // first: that's a tab or pane close, handled below.
            if b.closed_tabs.iter().any(|(_, w)| w == ws)
                || b.closed_panes.iter().any(|(_, w)| w == ws)
            {
                continue;
            }
            // Panes exiting never give `workspace_closed` (an emptied
            // workspace goes silently), so a pane that exited in the same
            // burst doesn't make this any less a person's close.
            let gone = exists(
                self.herdr
                    .call("workspace.get", json!({"workspace_id": ws}))
                    .await,
            );
            if gone != Some(false) {
                continue;
            }
            if !self.herdr_current() {
                return;
            }
            let m = self.mirrors.remove(i);
            log(format!(
                "workspace {ws} closed in Herdr: hiding session {} (`rex-herdr-cli unhide {}` shows it again)",
                m.label, m.session_id
            ));
            if let Err(e) = self.hidden.add(&m.session_id, &m.label) {
                log(format!("hidden sessions: {e:#}"));
            }
        }

        for (tab, _) in &b.closed_tabs {
            if self.is_retired(tab) {
                continue;
            }
            let Some((i, j)) = self.find_tab(tab) else {
                continue;
            };
            // As for workspaces, `tab_closed` never comes from panes
            // exiting. Herdr sends events in batches, so a pane of this tab
            // may well have exited in the same burst.
            let t = &self.mirrors[i].tabs[j];
            let sid = self.mirrors[i].session_id.clone();
            let window = t.window_id.clone();
            explained.insert(tab.clone());
            dirty.insert(sid.clone());
            if window.is_empty() {
                continue; // the placeholder of a session with no windows
            }
            if exists(self.herdr.call("tab.get", json!({"tab_id": tab})).await) != Some(false) {
                continue;
            }
            self.mirrors[i].tabs.remove(j);
            let r = self
                .act(
                    "session.close_window",
                    json!({"session_id": sid, "window_id": window}),
                )
                .await;
            match r {
                Ok(_) => log(format!(
                    "tab {tab} closed in Herdr: closed Rex window {window}"
                )),
                Err(e) => log(format!("tab {tab} closed in Herdr: {e:#}")),
            }
        }

        for (pane, _) in &b.closed_panes {
            if self.is_retired(pane) || self.has_exited(pane) {
                continue;
            }
            let Some((i, j, block)) = self.find_pane(pane) else {
                continue;
            };
            let sid = self.mirrors[i].session_id.clone();
            let tab = self.mirrors[i].tabs[j].tab_id.clone();
            explained.insert(tab.clone());
            dirty.insert(sid.clone());
            if exists(self.herdr.call("pane.get", json!({"pane_id": pane})).await) != Some(false) {
                continue;
            }
            self.mirrors[i].tabs[j].panes.remove(&block);
            let r = self
                .act("block.close", json!({"session_id": sid, "block_id": block}))
                .await;
            match r {
                Ok(_) => log(format!(
                    "pane {pane} closed in Herdr: closed Rex block {block}"
                )),
                Err(e) => log(format!("pane {pane} closed in Herdr: {e:#}")),
            }
        }
    }

    /// Workspaces and tabs a person made. Returns true if session order
    /// may have changed.
    async fn creations(&mut self, b: &Burst, dirty: &mut BTreeSet<String>) -> bool {
        let mut reorder = false;
        for ws in &b.created_workspaces {
            if self.is_retired(ws) || self.find_workspace(ws).is_some() {
                continue;
            }
            if b.created_by_move.contains(ws) {
                // Rex can't move a block to another session; the pane goes
                // and reconcile puts the block back where Rex has it.
                log(format!(
                    "workspace {ws}: a pane was moved to a new workspace, which Rex can't do; closing it"
                ));
                self.retire(ws);
                let _ = self
                    .herdr
                    .call("workspace.close", json!({"workspace_id": ws}))
                    .await;
                continue;
            }
            let Ok(info) = self
                .herdr
                .call("workspace.get", json!({"workspace_id": ws}))
                .await
            else {
                continue;
            };
            // Herdr may make a workspace itself when its session empties
            // (say once every session is hidden); a person's new one has
            // the mirrored ones beside it.
            if self
                .workspace_ids()
                .await
                .is_ok_and(|ids| ids == [ws.as_str()])
            {
                log(format!(
                    "workspace {ws}: the only one in the session, maybe Herdr's own; ignored"
                ));
                continue;
            }
            let label = s(&info["workspace"]["label"]);
            if self
                .creating
                .lock()
                .unwrap()
                .iter()
                .any(|(l, _)| *l == label)
            {
                continue; // sync's own, from a call that failed
            }
            // Only a fresh workspace: one tab with one shell.
            let Ok(tabs) = self.live_tabs(ws).await else {
                continue;
            };
            let [(tab, _)] = &tabs[..] else {
                log(format!("workspace {ws}: not a new one; ignored"));
                continue;
            };
            let Ok(layout) = self
                .herdr
                .call("layout.export", json!({"tab_id": tab}))
                .await
            else {
                continue;
            };
            let root = &layout["layout"]["root"];
            let mut shells = Vec::new();
            shell_panes(root, &mut shells);
            if root["type"] != "pane" || shells.len() != 1 {
                log(format!("workspace {ws}: not a new one; ignored"));
                continue;
            }
            let r = self
                .act(
                    "session.create",
                    json!({"label": label, "initial_windows": [{"layout": {"block": {"flavor": SHELL}}}]}),
                )
                .await;
            let sid = match r {
                Ok(r) => s(&r.payload["session_id"]),
                Err(e) => {
                    log(format!("workspace {ws} created in Herdr: {e:#}"));
                    continue;
                }
            };
            log(format!(
                "workspace {ws} created in Herdr: created Rex session {sid}"
            ));
            if !self.only.is_empty() {
                self.only.push(sid.clone());
            }
            // The workspace becomes the session's: reconcile fills it and
            // closes the shell's tab.
            self.retire(tab);
            self.mirrors.push(Mirror {
                session_id: sid.clone(),
                label: label.clone(),
                workspace_id: Some(ws.clone()),
                tabs: Vec::new(),
            });
            dirty.insert(sid);
            reorder = true;
        }

        for (tab, ws) in &b.created_tabs {
            if self.is_retired(tab)
                || self.find_tab(tab).is_some()
                || b.created_by_move.contains(tab)
                || b.created_workspaces.contains(ws)
            {
                continue;
            }
            let Some(i) = self.find_workspace(ws) else {
                continue;
            };
            let Ok(layout) = self
                .herdr
                .call("layout.export", json!({"tab_id": tab}))
                .await
            else {
                continue; // gone already
            };
            let root = &layout["layout"]["root"];
            let mut shells = Vec::new();
            shell_panes(root, &mut shells);
            if root["type"] != "pane" || shells.len() != 1 {
                continue; // reconcile closes it
            }
            let label = match self.herdr.call("tab.get", json!({"tab_id": tab})).await {
                Ok(r) => s(&r["tab"]["label"]),
                Err(_) => continue,
            };
            let sid = self.mirrors[i].session_id.clone();
            let r = self
                .act(
                    "session.new_window",
                    json!({"session_id": sid, "window_label": label, "layout": {"block": {"flavor": SHELL}}, "focus": false}),
                )
                .await;
            let window = match r {
                Ok(r) => s(&r.payload["window_id"]),
                Err(e) => {
                    log(format!("tab {tab} created in Herdr: {e:#}"));
                    continue;
                }
            };
            log(format!(
                "tab {tab} created in Herdr: created Rex window {window}"
            ));
            // The tab becomes the window's; its layout never matches, so
            // reconcile replaces the shell with the window's `attach`, at
            // once.
            self.release(tab);
            self.mirrors[i].tabs.push(TabMirror {
                window_id: window,
                tab_id: tab.clone(),
                label,
                layout: String::new(),
                ratios: Vec::new(),
                panes: HashMap::new(),
                zoomed: None,
            });
            dirty.insert(sid);
        }
        reorder
    }

    /// Panes moved between tabs. Only a move to another tab of the same
    /// session maps to Rex (`session.move_block`).
    async fn pane_moves(
        &mut self,
        b: &Burst,
        dirty: &mut BTreeSet<String>,
        explained: &mut HashSet<String>,
    ) {
        for d in &b.moved_panes {
            let (from_tab, from_pane) = (s(&d["previous_tab_id"]), s(&d["previous_pane_id"]));
            let (to_tab, pane) = (s(&d["pane"]["tab_id"]), s(&d["pane"]["pane_id"]));
            if self.is_retired(&from_tab) || self.is_retired(&from_pane) {
                continue; // sync's own (a split's scratch tab)
            }
            let Some((i, _, block)) = self.find_pane(&from_pane) else {
                continue;
            };
            explained.insert(from_tab.clone());
            explained.insert(to_tab.clone());
            dirty.insert(self.mirrors[i].session_id.clone());
            let to = self.find_tab(&to_tab);
            if let Some((k, _)) = to {
                dirty.insert(self.mirrors[k].session_id.clone());
            }
            self.release(&from_tab);
            if let Some(created) = d["created_tab"]["tab_id"].as_str() {
                self.release(created); // reconcile closes it
            }
            if to.map(|(k, _)| k) != Some(i) {
                log(format!(
                    "pane {pane}: moved out of its Rex session's tabs, which Rex can't do; restoring"
                ));
                continue;
            }
            let Ok(layout) = self
                .herdr
                .call("layout.export", json!({"tab_id": to_tab}))
                .await
            else {
                continue;
            };
            let Some((anchor, direction, side, ratio)) =
                placement(&layout["layout"]["root"], &pane)
            else {
                log(format!(
                    "pane {pane}: moved next to a split; not mapped, restoring"
                ));
                self.release(&to_tab);
                continue;
            };
            let sid = self.mirrors[i].session_id.clone();
            let r = self
                .act(
                    "session.move_block",
                    json!({"session_id": sid, "block_id": block, "anchor_block_id": anchor, "direction": direction, "side": side, "ratio": ratio}),
                )
                .await;
            match r {
                Ok(_) => log(format!(
                    "pane {pane} moved in Herdr: moved Rex block {block}"
                )),
                Err(e) => log(format!("pane {pane} moved in Herdr: {e:#}")),
            }
        }
    }

    /// Compare a mirrored tab's layout in Herdr with what sync knows, and
    /// send Rex what a person changed: a split, a ratio, zoom, or two panes
    /// swapped. Anything else is left for reconcile to restore.
    async fn inspect_tab(&mut self, tab: &str, dirty: &mut BTreeSet<String>) {
        let Some((i, j)) = self.find_tab(tab) else {
            return;
        };
        let sid = self.mirrors[i].session_id.clone();
        let layout = match self
            .herdr
            .call("layout.export", json!({"tab_id": tab}))
            .await
        {
            Ok(r) => r["layout"].clone(),
            Err(e) => {
                if vanished(&e) {
                    // Gone: reconcile waits for a close event, unless its
                    // panes all exited (see on_herdr_events).
                    dirty.insert(sid);
                }
                return;
            }
        };
        if self.mirrors[i].tabs[j].layout.is_empty() {
            return; // a new tab made a window; reconcile replaces it
        }
        let live = Live::of(&layout);
        let mut shells = Vec::new();
        shell_panes(&layout["root"], &mut shells);
        if let [shell] = &shells[..] {
            self.split_from_herdr(i, j, &layout, shell).await;
            dirty.insert(sid);
            return;
        }
        let t = &self.mirrors[i].tabs[j];
        if !shells.is_empty() || t.window_id.is_empty() {
            if live.shape != t.layout {
                log(format!(
                    "tab {tab}: panes added in Herdr that Rex can't follow; restoring"
                ));
                self.release(tab);
                dirty.insert(sid);
            }
            return;
        }
        if live.shape != t.layout {
            dirty.insert(sid.clone());
            if t.panes.values().any(|p| self.has_exited(p)) {
                log(format!("tab {tab}: an attach exited; rebuilding"));
                return;
            }
            if let Some((x, y)) = swapped(&t.layout, &live.shape) {
                let r = self
                    .act(
                        "session.swap_blocks",
                        json!({"session_id": sid, "block_id": x, "other_block_id": y}),
                    )
                    .await;
                match r {
                    Ok(_) => log(format!(
                        "tab {tab}: panes swapped in Herdr: swapped Rex blocks"
                    )),
                    Err(e) => log(format!("tab {tab}: panes swapped in Herdr: {e:#}")),
                }
                return;
            }
            log(format!(
                "tab {tab}: layout changed in Herdr in a way Rex can't follow ({}); restoring",
                live.shape
            ));
            self.release(tab);
            return;
        }

        // Same shape: ratios and zoom.
        let changed: Vec<(usize, Vec<bool>, f64)> = live
            .ratios
            .iter()
            .zip(&t.ratios)
            .enumerate()
            .filter(|(_, ((_, have), (_, was)))| (have - was).abs() > RATIO_MOVED)
            .map(|(k, ((path, have), _))| (k, path.clone(), *have))
            .collect();
        for (k, path, ratio) in changed {
            let n = node_at(&layout["root"], &path);
            let (Some(before), Some(after)) = (first_block(&n["first"]), first_block(&n["second"]))
            else {
                continue;
            };
            let direction = if n["direction"] == "down" {
                "vertical"
            } else {
                "horizontal"
            };
            let r = self
                .act(
                    "session.resize_pane",
                    json!({"session_id": sid, "direction": direction, "before_block_id": before, "after_block_id": after, "ratio": ratio}),
                )
                .await;
            match r {
                Ok(_) => {
                    log(format!(
                        "tab {tab}: split {path:?} moved to {ratio:.3} in Herdr"
                    ));
                    self.mirrors[i].tabs[j].ratios[k].1 = ratio;
                    dirty.insert(sid.clone());
                }
                Err(e) => log(format!("tab {tab}: split ratio changed in Herdr: {e:#}")),
            }
        }
        let t = &self.mirrors[i].tabs[j];
        if live.zoomed != t.zoomed.is_some() {
            let block = if live.zoomed {
                live.focused
                    .as_ref()
                    .and_then(|p| t.panes.iter().find(|(_, q)| *q == p))
                    .map(|(b, _)| b.clone())
            } else {
                t.zoomed.clone()
            };
            let Some(block) = block else { return };
            let r = self
                .act(
                    "session.zoom_block",
                    json!({"session_id": sid, "block_id": block, "zoom": live.zoomed}),
                )
                .await;
            match r {
                Ok(_) => {
                    log(format!(
                        "tab {tab}: zoom {} in Herdr",
                        if live.zoomed { "on" } else { "off" }
                    ));
                    self.mirrors[i].tabs[j].zoomed = live.zoomed.then_some(block);
                    dirty.insert(sid);
                }
                Err(e) => log(format!("tab {tab}: zoom changed in Herdr: {e:#}")),
            }
        }
    }

    /// A person split a pane: Herdr made shell pane `shell` beside it. Make
    /// the block in Rex, then put an `attach` for it where the shell is:
    /// start it in a scratch tab, move it next to the shell and close the
    /// shell, so no other pane in the tab restarts. If that fails, reconcile
    /// rebuilds the tab.
    async fn split_from_herdr(&mut self, i: usize, j: usize, layout: &Value, shell: &str) {
        let tab = self.mirrors[i].tabs[j].tab_id.clone();
        let Some((anchor, direction, side, ratio)) = placement(&layout["root"], shell) else {
            log(format!(
                "tab {tab}: new pane {shell} isn't beside a terminal pane; not mapped, restoring"
            ));
            self.retire(shell);
            self.release(&tab);
            return;
        };
        let sid = self.mirrors[i].session_id.clone();
        let r = self
            .act(
                "session.new_split",
                json!({"session_id": sid, "anchor_id": anchor, "direction": direction, "side": side, "ratio": ratio, "layout": {"block": {"flavor": SHELL}}, "focus": false}),
            )
            .await;
        let block = match r {
            Ok(r) => s(&r.payload["block_ids"][0]),
            Err(e) => {
                log(format!("tab {tab}: pane split in Herdr: {e:#}"));
                self.retire(shell);
                self.release(&tab);
                return;
            }
        };
        log(format!(
            "tab {tab}: pane split in Herdr: created Rex block {block}"
        ));
        let ws = self.mirrors[i].workspace_id.clone().unwrap_or_default();
        let focused = layout["focused_pane_id"] == shell;
        let herdr_dir = if direction == "vertical" {
            "down"
        } else {
            "right"
        };
        if let Err(e) = self
            .place_attach(&ws, &tab, shell, &sid, &block, herdr_dir, focused)
            .await
        {
            log(format!(
                "tab {tab}: couldn't put block {block} in place ({e:#}); rebuilding the tab"
            ));
            self.release(&tab);
        }
        self.retire(shell);
    }

    #[allow(clippy::too_many_arguments)]
    async fn place_attach(
        &self,
        ws: &str,
        tab: &str,
        shell: &str,
        sid: &str,
        block: &str,
        herdr_dir: &str,
        focus: bool,
    ) -> Result<()> {
        let mut cmd = self.attach_cmd.clone();
        cmd.extend([sid.to_owned(), block.to_owned()]);
        let r = self
            .herdr
            .call(
                "layout.apply",
                json!({"workspace_id": ws, "tab_label": "rex-herdr-cli", "root": {"type": "pane", "command": cmd}}),
            )
            .await?;
        let scratch = s(&r["layout"]["tab_id"]);
        let pane = s(&r["layout"]["root"]["pane_id"]);
        // Not the pane: it keeps its ID when it moves into the tab.
        self.retire(&scratch);
        let moved = self
            .herdr
            .call(
                "pane.move",
                json!({"pane_id": pane, "destination": {"type": "tab", "tab_id": tab, "split": herdr_dir, "target_pane_id": shell}, "focus": focus}),
            )
            .await;
        if let Err(e) = moved {
            let _ = self
                .herdr
                .call("tab.close", json!({"tab_id": scratch}))
                .await;
            return Err(e);
        }
        self.retire(shell);
        self.herdr
            .call("pane.close", json!({"pane_id": shell}))
            .await?;
        Ok(())
    }

    async fn renames(&mut self, b: &Burst, dirty: &mut BTreeSet<String>) {
        for (tab, label) in &b.renamed_tabs {
            let Some((i, j)) = self.find_tab(tab) else {
                continue;
            };
            let t = &self.mirrors[i].tabs[j];
            if *label == t.label || t.window_id.is_empty() || self.renamed_by_sync(tab, label) {
                // Sync's own rename, or the placeholder. Never sent to
                // Rex: a window without a label keeps none, though sync
                // names its tab after a title.
                continue;
            }
            // An old event: the tab has been renamed again since.
            match self.herdr.call("tab.get", json!({"tab_id": tab})).await {
                Ok(r) if r["tab"]["label"] == label.as_str() => {}
                _ => continue,
            }
            let (sid, window) = (self.mirrors[i].session_id.clone(), t.window_id.clone());
            let r = self
                .act(
                    "session.set_window_label",
                    json!({"session_id": sid, "window_id": window, "label": label}),
                )
                .await;
            match r {
                Ok(_) => {
                    log(format!("tab {tab} renamed in Herdr to {label:?}"));
                    self.mirrors[i].tabs[j].label = label.clone();
                }
                Err(e) => log(format!("tab {tab} renamed in Herdr: {e:#}")),
            }
            dirty.insert(sid);
        }
        for (ws, label) in &b.renamed_workspaces {
            let Some(i) = self.find_workspace(ws) else {
                continue;
            };
            if *label == self.mirrors[i].label {
                continue;
            }
            match self
                .herdr
                .call("workspace.get", json!({"workspace_id": ws}))
                .await
            {
                Ok(r) if r["workspace"]["label"] == label.as_str() => {}
                _ => continue,
            }
            let sid = self.mirrors[i].session_id.clone();
            let r = self
                .act(
                    "session.set_label",
                    json!({"session_id": sid, "label": label}),
                )
                .await;
            match r {
                Ok(_) => {
                    log(format!("workspace {ws} renamed in Herdr to {label:?}"));
                    self.mirrors[i].label = label.clone();
                }
                Err(e) => log(format!("workspace {ws} renamed in Herdr: {e:#}")),
            }
            dirty.insert(sid);
        }
    }

    /// Whether sync renamed `tab` to `label` lately (`Sync::tab_renames`).
    fn renamed_by_sync(&self, tab: &str, label: &str) -> bool {
        self.tab_renames
            .lock()
            .unwrap()
            .iter()
            .any(|(t, l, _)| t == tab && l == label)
    }

    /// A tab moved within its workspace: `session.move_window`. Sync's own
    /// moves leave the tabs in Rex's order, so they need nothing.
    async fn tab_order(&mut self, b: &Burst, dirty: &mut BTreeSet<String>) {
        let workspaces: BTreeSet<&String> = b.moved_tabs.iter().map(|(ws, _)| ws).collect();
        for ws in workspaces {
            let Some(i) = self.find_workspace(ws) else {
                continue;
            };
            let Ok(live) = self.live_tabs(ws).await else {
                continue;
            };
            let m = &self.mirrors[i];
            let window_of = |tab: &str| {
                m.tabs
                    .iter()
                    .find(|t| t.tab_id == tab && !t.window_id.is_empty())
                    .map(|t| t.window_id.clone())
            };
            let have: Vec<String> = live.iter().filter_map(|(id, _)| window_of(id)).collect();
            let want: Vec<String> = m
                .tabs
                .iter()
                .map(|t| t.window_id.clone())
                .filter(|w| have.contains(w))
                .collect();
            if have == want {
                continue;
            }
            let Some(window) = b
                .moved_tabs
                .iter()
                .rev()
                .filter(|(w, _)| w == ws)
                .find_map(|(_, tab)| window_of(tab))
            else {
                continue;
            };
            // The moved tab may be gone from Herdr already.
            let Some(at) = have.iter().position(|w| *w == window) else {
                continue;
            };
            let mut params = json!({"session_id": m.session_id, "window_id": window});
            if let Some(before) = have.get(at + 1) {
                params["before_window_id"] = json!(before);
            }
            let sid = m.session_id.clone();
            match self.act("session.move_window", params).await {
                Ok(_) => log(format!("tab moved in Herdr: moved Rex window {window}")),
                Err(e) => log(format!("tab moved in Herdr: {e:#}")),
            }
            dirty.insert(sid);
        }
    }

    /// A workspace moved: `session.move`. Returns true if Herdr's order
    /// needs putting right.
    async fn workspace_order(&mut self, b: &Burst) -> bool {
        if b.moved_workspaces.is_empty() {
            return false;
        }
        let (Ok(live), Ok(list)) = (
            self.workspace_ids().await,
            self.rex.call("session.list", json!({})).await,
        ) else {
            return false;
        };
        let session_of = |ws: &str| {
            self.mirrors
                .iter()
                .find(|m| m.workspace_id.as_deref() == Some(ws))
                .map(|m| m.session_id.clone())
        };
        let have: Vec<String> = live.iter().filter_map(|ws| session_of(ws)).collect();
        let want: Vec<String> = list.payload["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["session_id"].as_str())
            .filter(|id| have.iter().any(|h| h == id))
            .map(str::to_owned)
            .collect();
        if have == want {
            return false;
        }
        let moved = b
            .moved_workspaces
            .iter()
            .rev()
            .flatten()
            .find_map(|ws| session_of(ws))
            .or_else(|| {
                // No name in the event: the first that's out of place.
                have.iter()
                    .zip(&want)
                    .find(|(h, w)| h != w)
                    .map(|(h, _)| h.clone())
            });
        let Some(sid) = moved else { return true };
        // The moved workspace may be gone from Herdr already.
        let Some(at) = have.iter().position(|h| *h == sid) else {
            return true;
        };
        let mut params = json!({"session_id": sid});
        if let Some(before) = have.get(at + 1) {
            params["before_session_id"] = json!(before);
        }
        match self.act("session.move", params).await {
            Ok(_) => log(format!("workspace moved in Herdr: moved Rex session {sid}")),
            Err(e) => log(format!("workspace moved in Herdr: {e:#}")),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_of_two_blocks() {
        let want = "(right [block:a] (down [block:b] [block:c]))";
        assert_eq!(
            swapped(want, "(right [block:c] (down [block:b] [block:a]))"),
            Some(("block:a".into(), "block:c".into()))
        );
        assert_eq!(swapped(want, want), None);
        assert_eq!(swapped(want, "(right [block:a] [block:b])"), None);
        assert_eq!(
            swapped(want, "(down [block:c] (down [block:b] [block:a]))"),
            None
        );
        assert_eq!(
            swapped(want, "(right [?] (down [block:b] [block:a]))"),
            None
        );
    }

    #[test]
    fn placement_of_a_new_pane() {
        let root = json!({"type": "split", "direction": "right", "ratio": 0.7,
            "first": {"type": "split", "direction": "down", "ratio": 0.4,
                "first": {"type": "pane", "pane_id": "w1:p1", "command": ["rex-herdr-cli", "attach", "session:s", "block:a"]},
                "second": {"type": "pane", "pane_id": "w1:p3"}},
            "second": {"type": "pane", "pane_id": "w1:p2", "command": ["rex-herdr-cli", "attach", "session:s", "block:b"]}});
        assert_eq!(
            placement(&root, "w1:p3"),
            Some(("block:a".into(), "vertical", "after", 0.4))
        );
        // Beside a split: no single block to anchor at.
        assert_eq!(placement(&root, "w1:p2"), None);
        let mut shells = Vec::new();
        shell_panes(&root, &mut shells);
        assert_eq!(shells, ["w1:p3"]);
        assert_eq!(first_block(node_at(&root, &[false])), Some("block:a"));
    }

    #[test]
    fn burst_sorts_events() {
        let mut b = Burst::default();
        for ev in [
            json!({"event": "pane_exited", "data": {"pane_id": "w1:p1", "workspace_id": "w1"}}),
            json!({"event": "workspace_closed", "data": {"workspace_id": "w2"}}),
            json!({"event": "pane_closed", "data": {"pane_id": "w2:p1", "workspace_id": "w2"}}),
            json!({"event": "layout_updated", "data": {"layout": {"tab_id": "w1:t1"}}}),
        ] {
            b.add(&ev);
        }
        assert!(b.exited.contains("w1:p1"));
        assert_eq!(b.closed_workspaces, ["w2"]);
        assert_eq!(b.closed_panes, [("w2:p1".to_owned(), "w2".to_owned())]);
        assert!(b.touched_tabs.contains("w1:t1"));
    }
}
