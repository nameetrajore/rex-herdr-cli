# M3: Herdr actions become Rex calls

status: done
milestone: M3
depends: 011

Map Herdr `pane.*`, `tab.*`, `workspace.*` events to Rex calls; Herdr's layout only changes from the Rex events that follow (spec §2). Decide first: closing a pane closes or detaches the Rex block (open question 3), and the ownership policy (open question 4).

**Outcome (2026-12-02):** `sync` subscribes to Herdr events (`Client::subscribe`) and turns a person's changes into Rex calls (src/sync/twoway.rs); the mapping, the hidden-session store and how sync tells its own changes from a person's are in SPEC §5. Decisions: closing a pane or tab closes the Rex block or window (undoable); closing a workspace hides the session (`rex-herdr-cli hidden`, `rex-herdr-cli unhide`); focus is not sent. Ownership stays as decided in §7.
- Reconcile now compares Rex with Herdr's actual layouts, labels and workspace order instead of what sync last built, so a change Rex followed isn't rebuilt, and a change Rex hasn't seen yet is left alone for up to 3 s.
- `tools/m3-check.sh` (throwaway session, `sync --only`, actions through Herdr's socket API via `tools/herdr-call.py`, then `verify` and Rex's state): splits right/down (other panes keep running), ratio, zoom on/off, tab and workspace rename, new tab, tab move, swap, pane moved to another tab, pane moved to a new tab undone, pane close, tab close, hide/unhide, new workspace → Rex session, workspace move. Negative checks: a Rex-side split rebuilds the tab and closes no block; `kill -9` of an `attach` closes no block and the pane comes back; a Rex-side block close closes nothing else; stopping and restarting sync closes nothing; the sync log has no errors. 47/47 in three consecutive runs (two after the last change); m1 16/16, m2 15/15, own 6/6.
- Known holes: a person's action during the first seconds of `sync` startup, or while the Herdr subscription is down, is missed and undone. A tab closed by a person within the same moment that Rex closes all its blocks is treated as Rex's doing. Ratio drags send one `resize_pane` per burst (≤1 s). Workspaces and tabs created in Herdr get Herdr's default labels (e.g. `~`, `2`). Moving a pane to another session, a new tab, or beside a split isn't mapped and is undone.
