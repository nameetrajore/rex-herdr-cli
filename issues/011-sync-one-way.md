# M2: one-way mirror (`rex-herdr-cli sync`)

status: doing
milestone: M2
depends: 010, 014, 016

Project Rex sessions, windows and splits into Herdr from `session.attach_all` / `session.view` and follow Rex events. Keep a Rex ↔ Herdr ID table. Rebuild everything on restart. Spec §3.2, §5.

**Progress (2026-12-02):** `rex-herdr-cli sync [--herdr-session rex-local] [--only SESSION]` (src/sync.rs) and `rex-herdr-cli verify` (compares Herdr with Rex views; exit 1 on any difference). `tools/m2-check.sh` creates a throwaway Rex session, runs `sync --only` on it, and after each change waits for `verify`: initial projection, split, ratio change (panes kept), nested split, window rename, new window (tab order), zoom on/off, block closed, program exit, session rename, window closed, session destroyed, every block owned, sync log clean. 16/16, three runs in a row.
- Herdr facts used: `layout.apply` builds a fresh tab (processes restart; replacing a tab gives a new ID at the end, so `tab.move` puts it back); `set_split_ratio` path `[]` = root, `false/true` = first/second; a pane whose command exits closes, and an emptied tab and workspace close with it.
- Structural window changes rebuild the tab (its `attach`es repaint, ~1 s). Ratio, label and zoom changes are applied in place.
- Fixed while testing: `attach` registered SIGWINCH after startup, so the resize Herdr sends right after `layout.apply` was lost and Rex kept the wrong size; a workspace vanishing mid-reconcile (last tab closed by exiting `attach`es) is now retried.
- Not yet: Herdr-side drift (a user changing a ratio in Herdr) isn't detected; that's M3. Sessions created after start are mirrored, but `--only` by ID excludes them in tests. The ownership policy for sync-launched panes and the systemd units are next.

**Running (2026-12-02):** `rex-herdr-cli-sync@rex-local.service` (systemd user unit, `systemd/`) mirrors all sessions of the local Rex server. First attempt looped: a separate unit for the Herdr server raced Herdr's own machine connection, which starts the session over `ssh rex-local` when a client connects; the server unit failed, and `sync` (which required it) restarted every few seconds, rebuilding everything. Fixed by dropping the server unit: `sync` waits for the session and starts it with `systemd-run` only if nothing has. During that loop, sync-launched panes claimed two unowned terminals of a real session and resized them to 120×40; `attach --own focus` now changes nothing in Rex until focused or typed in (`tools/own-check.sh` checks an unowned block keeps size and owner). After the fix: no restarts in a minute, `verify` 0 differences, that session untouched.
Remaining for M2: decide on Herdr-side drift (M3), and a real-window check by the owner.
