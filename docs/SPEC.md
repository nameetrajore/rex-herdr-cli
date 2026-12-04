# rex-herdr-cli — Spec (draft, under discussion)

Make Rex sessions feel native inside Herdr on Linux.

Rex has no Linux client: Linux only gets the Rex server. Herdr is the terminal
workspace manager used on Linux. `rex-herdr-cli` connects the two. It mirrors Rex's
sessions, windows and splits as Herdr workspaces, tabs and panes. Each Herdr pane
is a live, interactive view of a Rex terminal.

Status: **draft**. Sections are marked **Agreed**, **Default (to discuss)** or
**Open**.

---

## 1. Goals

**Agreed**
- Rex sessions feel native inside Herdr. They are not a separate app shown in a pane.
- Mirror Rex's layout into Herdr: a session becomes a workspace, a window becomes
  a tab, a block (terminal) becomes a pane, and split ratios carry over.
- Full control from Herdr: create, kill, rename, split, move and attach.
- Works against several Rex servers: the Linux laptop Herdr runs on, a dev
  server (`dev`), and a MacBook Pro, all on the same tailnet.
- Main workloads: **nvim** and **coding agents** (pi, Claude, …), plus copy and
  paste and dragging image files in (e.g. for notes).
- Clipboard feels native: the system keybindings (the desktop's Super+C / Super+V) work
  unchanged.
- Written in **Rust**. We want to own and understand it, which is why we are not
  forking `nivox/rex-attach`.

**Non-goals (v1)**
- Replacing Rex.app on macOS.
- Rendering Rex floating layers (see §6).
- Inline images in the terminal (Kitty graphics, sixel). This is not requested yet.

## 2. Source of truth

**Agreed**
- **Rex is the source of truth.** Herdr is a projection of it.
- A layout action in Herdr (split, close, rename, move) is turned into a Rex API
  call. Herdr's layout is then updated from the Rex events that follow. Herdr is
  never changed first and reconciled later.
- If Rex.app on the Mac and Herdr change the same session at the same time, Rex
  decides the order. Herdr follows.

## 3. Components

### 3.1 `rex-herdr-cli attach <server> <block>`
A pipe for one terminal that runs inside a Herdr pane.

- Streams the block's output (Rex data connection, `rex.data.terminal.v1`) to stdout.
- Forwards stdin to Rex: keys, mouse, focus, and bracketed paste as a `paste`
  `block.event`.
- Forwards pane resizes with `com.superlogical.terminal.resize`.
- **Clipboard out:** turns the `clipboard_written` event (a program inside Rex
  copied with OSC 52, e.g. nvim `"+y` on `dev`) into `wl-copy`.
- **Clipboard in:** Super+V reaches us as a bracketed paste from the outer
  terminal and is forwarded as a Rex `paste` event.
- **Image or file drag:** the outer terminal pastes the dropped file's path.
  - For a local server, forward the paste as is.
  - For a remote server, if the pasted text is one or more local paths that
    exist, upload them with `com.superlogical.terminal.upload_begin` over a
    `rex.data.bytes.v1` stream. Rex then types the remote paths. Otherwise paste
    as normal.
- Survives network drops (issue 013): the control connection reconnects with
  Rex's reconnect token, and the data stream resumes from the last byte
  (RESUME), or starts over with a repaint if Rex lost it. Both connections
  ping every 15 s and count 40 s of silence as a drop; wss sockets also use
  TCP keepalive. A whole handshake (connect, TLS, upgrade, hello and welcome)
  gives up after 15 s, so a link that dies mid-handshake is retried rather
  than waited on for good. Retries wait 0.25 s doubling to 5 s, then up to
  30 s after 3 minutes offline, each jittered down by up to half. If Rex
  didn't keep the client (away over 60 s), `attach` owns nothing: it attaches
  again and only then asks for the block back (`own_block` `request`) if it
  owned it. A resize is sent only while the pane owns the block. The pane
  title says `reconnecting` meanwhile; keys typed while offline for over 15 s
  are dropped.
- Ends cleanly on `block closed` (close code 4000).
- **Agent status:** reports what runs in the block as the pane's Herdr agent
  (`pane.report_agent`), for any program (src/agent.rs, issue 017):
  - The agent is the foreground process (or a parent of it) whose name matches
    one of Herdr's agent manifests (`server.agent_manifests`, with aliases from
    the manifest files), from Rex's `process_changed` events.
  - Its state comes from the program's own OSC 7501 status
    (`program_status_changed` / `program_status_removed`) when it reports one:
    blocked beats working beats the rest, and `done`/`error` show as idle.
    pi, Claude Code and opencode report it. Records of a program that left the
    foreground are ignored.
  - Otherwise, for a known agent (codex), Herdr's own screen rules decide:
    `agent.explain` on our pane, read every second while output arrives. Once
    a pane's agent is reported, Herdr takes its state from reports only and no
    longer applies screen rules itself; reporting `unknown` doesn't change that.
  - Any other program that reports OSC 7501 shows under the `app` it reports.
  - Released when none of these applies any more, and when `attach` exits.

### 3.2 `rex-herdr-cli sync`
A daemon that maps Rex onto Herdr. Runs as a systemd user unit, one per Rex
server, which also starts that server's Herdr session (decided 2026-12-02,
issue 014).

- Subscribes to Rex: `session.attach_all` plus `session.attach` per session, with
  `session_view_changed`, `window_*`, `block_*` and `session_*` events.
- Subscribes to Herdr through `events.subscribe` (`pane.*`, `tab.*`, `workspace.*`,
  `layout.updated`).
- Builds the Herdr layout with `layout.apply` / `tab.create` / `pane.split` /
  `layout.set_split_ratio`. Each pane runs `rex-herdr-cli attach …`.
- Maps Herdr user actions back to Rex calls (`session.new_split`,
  `session.new_window`, `block.close`, `session.close_window`,
  `session.set_*_label`, `session.move_block`, `session.zoom_block`, …).
- Keeps a mapping table: Rex IDs ↔ Herdr IDs.

### 3.3 Small CLI helpers
- `rex-herdr-cli ls [server]`: list sessions, windows and blocks.
- `rex-herdr-cli servers`: list configured servers and whether each is reachable.

## 4. Connectivity

**Agreed**
- **Stop using SSH. Use Tailscale.**
- This laptop: local Unix socket `/run/user/$UID/rex/server.sock`, or its tailnet
  name.
- Remote servers: Rex's built-in Tailscale access, `wss://<node>.<tailnet>.ts.net/api/control`
  and `/api/data`.
- Rex checks that the control and data connections come from the same user. Every
  node is on the same Tailscale login, so `allow_tailnet_members` stays `false`.

**Current state (checked 2026-12-02, issue 013)**
| Machine | Rex tailnet node | API revision |
| --- | --- | --- |
| The laptop | `<laptop-node>` | 29 |
| MacBook Pro | `<mac-node>` | 24 |
| dev | `<dev-node>` (`rex` on dev itself is a different, Perl tool: use `rex -S <dev-node>.<tailnet>.ts.net` from the laptop) | 17 |

**Agreed (2026-12-02, issue 013)**
- Every command takes `-S <server>` (or `$REX_SERVER`): `unix:///path`, an
  absolute socket path, `wss://host[:port]`, `https://host[:port]` or a bare
  `host[:port]`. TLS uses the web's roots (Tailscale serves real certificates).
  Rex host labels from `hosts.list` aren't read.
- No config file: one `sync` unit per server, `rex-herdr-cli-sync@<herdr-session>`,
  and its server in `~/.config/rex-herdr-cli/<herdr-session>.env` as
  `REX_SERVER=<address>` (none for the local server). `sync` puts `-S` on its
  panes' `attach` command lines.
- One Herdr session per server (§5).

## 5. Mapping and lifecycle

**Agreed**
- Rex session → Herdr workspace, labelled `<server>/<session-label>`.
- Rex window → Herdr tab.
- Rex block → Herdr pane running `rex-herdr-cli attach`.

**Decided (2026-12-03): tab names.** A tab takes its window's label. A window
without one has Rex's default, `Window <last 8 hex digits of its ID>`; its tab
is named as Rex.app names it instead: after the window's focused block, its
terminal title, else its foreground program, else that program's directory
(cut to 32 characters, control characters dropped), or for a block that isn't
a terminal its label, else the window's position (`1`, `2`, …). Sync follows
`title_changed` and `process_changed` block events (`session.attach_all` with
`event_scope: all`) and focus changes, at most once a second per session. A
name sync gives a tab is never sent to Rex (the window keeps no label); a
person renaming the tab sets the window's label, which then wins, and renaming
it to nothing gives the window its default back. Pane labels stay the block
labels.

**Agreed (2026-12-02)**
- Each Rex server gets its own **dedicated Herdr session**, shown as a Herdr
  machine in the sidebar of the normal `default` session (e.g. `rex-local`,
  `rex-dev`). `sync` owns that whole session; `default` is never touched.
- For the local Rex server this uses an SSH host, `rex-local`, that pipes to a
  private `sshd -i` (no listening port), because Herdr machines are SSH-only.
  See issue 018.
- This replaces the `<server>/` prefix on workspace labels: the machine name
  already says which server it is.

**Decided (2026-12-02, M3, issue 012):** what a person does in the
`rex-local` Herdr session becomes a Rex call; Herdr then follows the Rex
events like any client (src/sync/twoway.rs).

| In Herdr | Rex call |
| --- | --- |
| Close a pane | `block.close` (final) |
| Close a tab | `session.close_window` (final) |
| Close a workspace | none: the session is **hidden** (keeps running, not mirrored); `rex-herdr-cli hidden` lists, `rex-herdr-cli unhide <session>` brings it back within seconds |
| Split right / down | `session.new_split` beside the neighbouring pane's block (right = `horizontal`, down = `vertical`); an `attach` started in a scratch tab is moved into the shell's place (`pane.move`) and the shell closed, so other panes keep running |
| New tab | `session.new_window` (label = tab label); the tab is rebuilt with its `attach` |
| New workspace | `session.create` (label = workspace label, one shell window, using the workspace's requested cwd for local Rex); the workspace becomes its mirror |
| Rename tab / workspace | `session.set_window_label` / `session.set_label` |
| Split ratio | `session.resize_pane` |
| Zoom | `session.zoom_block` |
| Move a tab / workspace | `session.move_window` / `session.move` |
| Swap two panes | `session.swap_blocks` |
| Move a pane beside a pane of the same session | `session.move_block` |
| Anything else (pane to a new tab or workspace or another session, beside a split, extra shells) | none: logged, and Rex's layout restored |

- Herdr 0.9.5 does not emit `workspace_created` for the fallback shell it
  adds after the last workspace closes. That shell stays native; create a
  workspace explicitly to start work in Rex. On startup, sync leaves native
  workspaces with running foreground programs alone, and cleans up old
  bridge panes and idle shells.
- Closing a pane or tab in Herdr is final. Rex holds an `undoable` close only
  for a client that joined the session (`session.attach`), and only that
  client can call `client.undo_close`; `sync` uses `session.attach_all`, which
  joins none, so it sends no `undoable` (checked 2026-12-02: `undo_close`
  answered `not_found`).
- Explicitly configured session IDs (`--follow-cwd`) use their shell's current
  directory basename as the Rex label (`~` at home). Sync reads it once a
  second, only for mirrored sessions with exactly one tiled shell block in
  one window. While enabled, this takes precedence over manual names.
- Focus is never sent to Rex (issue 016).
- Hidden sessions are kept in `$XDG_STATE_HOME/rex-herdr-cli/hidden-<herdr-session>.json`
  (default `~/.local/state`); `verify` ignores them, and one Rex destroys is
  dropped from the list.
- Each pane's `attach` command ends with its block ID, which is how sync maps
  panes to blocks (read back with `layout.export`).
- **Telling a person's changes from sync's own.** Herdr events carry no
  origin. Measured on Herdr 0.9.5: a person closing a pane gives `pane_closed`;
  a pane's process ending for any reason (Rex closed the block, `attach`
  crashed or was killed) gives `pane_exited`, never `pane_closed`; closing a tab
  or workspace gives only `tab_closed` / `workspace_closed`; `layout.apply`
  replacing a tab gives `tab_created` + `tab_closed`; a tab or workspace that
  empties because its panes exited goes without an event; a Herdr server stop
  sends nothing (the subscription ends). So sync:
  - records every workspace, tab and pane it closes or replaces (`retired`),
    the labels of workspaces it creates and of tabs it renames (for 30 s), and
    ignores their events;
  - acts on a close only for something it mirrors, that it didn't retire, and
    that Herdr confirms is gone; `pane_exited` never closes a block, and a
    pane whose process ended is never closed as a block, whichever batch of
    events its `pane_closed` comes in, for a minute and for as long as its
    tab hasn't been rebuilt (Rex may be unreachable meanwhile);
  - drops a burst of events cut short by the subscription ending, and when it
    ends (the Herdr server stopped; a new one numbers workspaces, tabs and
    panes from the start again) forgets every Herdr ID it holds, makes no Rex
    call for any event of the old server, and starts over as on startup:
    rebuild, clean up old workspaces, subscribe;
  - compares reconcile with what Herdr shows (`layout.export`, labels, order),
    and leaves a difference Rex didn't cause alone for up to 3 s (or until the
    events are handled) so it isn't undone before it reaches Rex;
  - handles waiting Herdr events before each reconcile.
  When in doubt it makes no Rex call and restores Rex's state.
- A tab whose `attach` exits within 10 s of each build (say Rex refuses the
  data connection, "limit reached") isn't rebuilt in a loop: from the third
  such build in a row, sync waits 10 s, doubling to 5 minutes, before building
  the same layout again, and logs it. A tab that vanished meanwhile shows a
  placeholder pane.
- `--only` (or `$REX_HERDR_ONLY`, comma-separated) limits sync to sessions by
  ID, label or label glob (`rh-*`), checked as sessions appear and at each
  heal: a session renamed out of it stops being mirrored.
- Stopping `sync` changes nothing in Rex; starting it rebuilds the projection
  before it subscribes to Herdr events.
- Only one `sync` per Herdr session: it holds a `flock` on
  `$XDG_RUNTIME_DIR/rex-herdr/sync-<herdr-session>.lock` and a second one exits
  with an error (two would close each other's workspaces as leftovers). The
  lock path is shared with binaries from before the rename.

- **Keybindings that call Rex** (issue 020, optional): `rex-herdr-cli pane split
  right|down`, `pane close`, `tab new`, `tab close` find the focused pane's
  block from its `attach` command line (`$HERDR_ACTIVE_PANE_ID`,
  `layout.export`), make the Rex call and focus the result once sync shows
  it; in other panes they do Herdr's own action through its API. Bound in
  the person's own Herdr config, they work while sync restarts. Measured on
  Herdr 0.9.5: the client's config decides a key's action (a built-in runs
  as such; a command runs the pane server's command for that key, or nothing
  if it has none), so they can't be limited to Rex's sessions, and Herdr
  machines without the commands (`dev`) lose those keys. Not set up by
  install.sh; README has the change.

**Default (to discuss)**
- Herdr's keybindings drive layout, and Rex's Lua keymap is ignored.

**Open**
- What happens to Rex blocks that are detached (not placed in any window)?

## 6. Things Rex has that Herdr may not

**Default (to discuss)**
- Floating layers: not mirrored in v1.
- Zoom: mirrored both ways (`session.zoom_block` ↔ `pane.zoom`).
- Detached blocks: not shown in v1, but listed in `rex-herdr-cli ls`.

## 7. Terminal size and ownership

**Decided (2026-12-02):** panes that `sync` creates run `attach --own focus`:
they claim a block only if nobody owns it, and take it when the Herdr window
gains focus on the pane or when you type in it. Another device takes it back
the same way, so whichever screen you're using gets the size, and starting
`sync` doesn't resize terminals on other devices. A manual `rex-herdr-cli attach`
takes ownership at start (`--own start`). Tested by `tools/own-check.sh`.

The original discussion:

**Default (to discuss)**
- When a Rex-backed Herdr pane is focused, take ownership with
  `session.own_block` so the terminal resizes to the pane, like tmux attach does.
- Cost: Rex.app on the Mac sees a letterboxed or mis-sized view while Herdr owns
  the block.

**Open**
- Take ownership on focus, on attach, or only on an explicit command?
- Give ownership back when the pane loses focus, or keep it?

## 8. Rendering: the main technical risk

The Rex terminal stream starts with a **binary Ghostty snapshot** (`GHOSTSNP…`).
It is not plain VT escape codes. After the snapshot comes the program's raw
output, with Rex's own control messages mixed in.

Plan A, the first attempt:
1. Skip the snapshot. Its end is reliably marked by the first Rex `resize`
   control message (`ESC _ rex1;<nonce>;{"type":"resize",…} ESC \`) carrying the
   channel nonce from the WELCOME.
2. Draw the initial screen from `com.superlogical.terminal.format` with VT output.
3. Take ownership and resize, so full-screen programs (nvim, agent UIs) redraw.
4. From then on, pass raw output straight through, removing Rex's own control
   messages. Handle `resize`, `theme` and `child_exited`.

Notes on Plan A (2026-12-02):
- `terminal.format` with `vt` accepts `extra_modes`, `extra_kitty_keyboard`,
  `extra_keyboard`, `extra_cursor`, `extra_palette`, `extra_scrolling_region`,
  `extra_style` and more, so the repaint restores terminal modes (mouse,
  bracketed paste, Kitty keyboard), not only the visible text.
- The repaint comes over the control connection and the stream over the data
  connection, so they can race. Buffer stream output until the `format` reply
  arrives; the forced redraw in step 3 hides any overlap for full-screen apps.
- Herdr's own emulator is libghostty (issue 003), so the VT we emit is parsed by
  the same engine Rex uses. This doesn't remove the need for Plan A: a pane only
  accepts bytes as VT, not a snapshot.
- Output only fits a pane of the block's size (2026-12-03). While another
  device owns the block at another size, pi's rows past the pane's last row
  land on that row, and full-width lines from a wider device wrap and scroll
  the pane. A program that then redraws only changed rows leaves that damage
  after the pane takes the block back. So while the sizes differ, `attach`
  shows no output as it comes but repaints from `terminal.format` once output
  is quiet (150 ms, at most 500 ms late), with autowrap off so lines are cut
  at the pane's width and the bottom of the screen shows. It repaints in full
  when the sizes match again and when it becomes the owner. Checked by
  `tools/own-check.sh` with `tools/pinned-tui.py`.

Plan B, if A is glitchy:
- Link **libghostty-vt** and decode the snapshot properly. Then either keep our
  own screen model or re-emit it as VT. This is more robust and more work.

**Open**
- Does Herdr's terminal emulator pass through everything nvim and agents need?
  That means true colour, the Kitty keyboard protocol, mouse modes, bracketed
  paste, OSC 52 and focus events. Check this early in milestone 1.

## 9. Milestones

**Agreed**
1. **M1: Attach.** `rex-herdr-cli attach` against a session on the local Rex server (`/run/user/$UID/rex/server.sock`)
   works perfectly with nvim and a coding agent: keys, mouse, resize, Super+C/V,
   OSC 52 out, and dragging files in (upload path stubbed for local).
2. **M2: One-way mirror.** `sync` projects Rex sessions, windows and splits into
   Herdr and follows Rex events.
3. **M3: Two-way.** Herdr actions turn into Rex calls.
4. **M4: Multiple servers.** `dev` and the MacBook over Tailscale, including
   uploading dragged files to remote servers.

## 10. Protocol notes (Rex API revision 29)

- **Revisions:** the hello sends `api_revision: 29` and `api_min_revision: 17`;
  the server picks the newest both speak and every message uses that revision's
  shapes. Older than 17 fails with the server's 1008 reason or "rex-herdr-cli needs
  17 to 29". What differs from 29 for the calls rex-herdr-cli makes (docs diffed
  against `dev` (17) and the MacBook (24)): `tiled_zoomed_block_id` is missing
  in 17 (sync uses `zoomed_block_id` when it names a tiled block, below
  revision 24); `event_dropped`, `undoable` / `client.undo_close`,
  `idempotency_key` and the `com.superlogical.fs` block are newer but unused.
  Data connections, `own_block`, `attach_all`, the terminal methods and events
  rex-herdr-cli uses are the same.

- Docs: `curl -s --unix-socket /run/user/$UID/rex/server.sock http://rex/llms.txt`
  (the full API reference, about 6k lines). Method schemas are at `GET /api/help`.
- **Control connection:** a WebSocket at `/api/control`, subprotocol
  `rex.control.v1`. Messages are JSON text. Send `hello`
  (`api_revision: 29`, under 512 bytes, never compressed) within 5 s. The server
  sends `welcome`, then `request` / `response` / `event` messages. Event `seq`
  numbers combine with response `seq` to give consistent snapshots. The
  reconnect token keeps the client alive for 60 s.
- **Data connection:** a WebSocket at `/api/data`, subprotocol
  `rex.data.terminal.v1`.
  - Get a ticket first with `data.connect` (only allowed after `session.attach`).
  - Send a binary HELLO: `0x01` plus the 16-byte ticket.
  - The server replies with WELCOME: `0x81`, a 16-byte reconnect token, 3 zero
    bytes, a u32 resume window in ms and a u64 nonce, all little-endian.
  - RESUME is `0x02`, the token and a u64 count of bytes received.
- **Input:** `block.event` with `key` / `paste` / `mouse` / `wheel` / `focus`, or
  `com.superlogical.terminal.write` for raw text.
- **Terminal block events used:** `clipboard_written`, `selection_copied`,
  `title_changed`, `size_changed`, `child_exited`, `bell`, `desktop_notification`,
  `url_clicked`, `process_changed`, `program_status_changed`,
  `program_status_removed`. Rex sends `process_changed` whenever the foreground
  process changes and when a client starts receiving output; API revisions 17
  and 24 have the same three events, so nothing is polled.
- **Rex limitation:** Rex doesn't pass on a program's request to *read* the
  clipboard (an OSC 52 query). Pasting has to come from the client side.
- Herdr API: `herdr api schema --json` lists `events.subscribe`, `layout.apply`,
  `layout.export`, `layout.set_split_ratio`, `tab.*`, `pane.*`, `workspace.*`
  and `plugin.*`.

## 11. Open questions (summary)

1. Server config: our own file, or Rex's `hosts.list`? (Decided: neither; one env file per `sync` unit naming its server; §4.)
2. One Herdr view of all servers, or one per server? (Decided: one Herdr session per server, shown as a machine; §5.)
3. Closing a pane should close or detach the Rex block? (Decided: close, and the close is final; closing a workspace hides the session; §5.)
4. Size ownership policy: when to take it and when to give it back?
5. Is Herdr's VT passthrough good enough for nvim and agents? (Answer in M1.)
6. Plan A or B for the snapshot? (Decide after an M1 spike.)
7. Confirm which keys the desktop's Super+C / Super+V actually send to the terminal.
8. Should Rex floating layers ever map to Herdr popups or plugin panes?

Added 2026-12-02 from `docs/rex-vs-herdr.html`, which shows each case side by side:

9. **Focus** (decided 2026-12-02: Herdr keeps its own focus, issue 016): Rex keeps one active window and one focused block per session,
   shared by every client. Should Herdr follow it? Recommendation: no. Herdr keeps
   its own tab and pane focus and never sends focus changes to Rex. (Issue 016.)
10. **Agent detection** (resolved, issue 017): Herdr detects agents by a pane's process, which is
    `rex-herdr-cli attach`, so agents running in Rex don't appear in `herdr agent list`
    and can't be prompted through Herdr. Decided: `attach` reports them with
    `pane.report_agent`, from what Rex reports about the block (foreground
    process, OSC 7501 status) and Herdr's own manifests, for any program (§3.1).
11. **Non-terminal blocks:** the server also has `com.superlogical.fs`, `.tunnel`
    and `.onboarding` blocks. Suggested: a placeholder pane naming the block kind.
12. **Sessions with no windows:** show a placeholder tab, or hide the workspace?
    Check whether Herdr allows an empty workspace.
13. **Program exited, block still open** (`child_exited`): suggested, print one dim
    line and keep the pane until Rex closes the block.
14. **Herdr-only actions before M3** (resolved by M3, §5): a split made in Herdr
    becomes a Rex split; panes Rex can't express are removed.
15. **Clipboard with Rex.app attached:** does `clipboard_written` also put the text
    on the Mac's clipboard? To verify.
16. **Titles, bells and notifications:** suggested, title as OSC 2, bell as BEL,
    notification as OSC 9/777 or `notify-send`.
17. **Colours** (done: `attach` sends the pane's colours, src/theme.rs): ignore Rex's `theme` and send Herdr's colours with
    `terminal.set_theme` while we own the block.
18. **Scrollback:** does the repaint include scrollback or only the visible
    screen? After a re-attach, history may appear twice.
19. **Ownership taken back by the Mac:** reclaim on next keypress or focus, or
    show a "Mac owns this" line instead of a cropped screen? Avoid two clients
    stealing ownership back and forth.
20. **Rex server restart:** do block IDs and running programs survive? To verify.
