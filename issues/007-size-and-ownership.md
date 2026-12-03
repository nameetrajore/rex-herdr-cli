# Size and ownership

status: done
milestone: M1
depends: 006

Call `session.own_block` and send `com.superlogical.terminal.resize` at start and on SIGWINCH, so full-screen programs redraw. Policy for when to take and give back ownership is still open (spec §7, open question 4); start with "on attach, keep it".

**Progress (2026-12-02):** `attach` takes ownership on start and resizes on SIGWINCH. Tested in a `default` pane: splitting it took Rex from 249 → 125 → 249 columns and nvim relaid out. Finding: Herdr only resizes panes on the machine a client is viewing; an unviewed `rex-local` pane stays at Herdr's default 120×40 while the PTY keeps its last size. Still to do: react to `block_owner_changed` (the Mac taking it back, open question 19) and decide the give-back policy.
- `block_owner_changed` handled: when another client takes the block, `attach` notes it, and the next key typed in the pane takes it back and resizes (not on focus, so two clients don't steal it back and forth). Not yet tested against Rex.app; needs the Mac.
- Tested in `rex-local` with `tools/m1-check.sh` (2026-12-02): ownership on attach, Rex size = pane size, resize follows.

**Outcome (2026-12-02):** policy decided and implemented (spec §7): `attach --own focus` for panes `sync` creates (request at start; take on Herdr window focus-in on the pane or on a keypress), `--own start` for manual attach. `attach` turns on focus reporting for its own pane and passes focus events to the Rex program only if the program asked for them. `tools/own-check.sh` (another device simulated by a second attach on a 50×20 pty): 5/5. Herdr sends focus-in to the focused pane when its window gains focus; API `pane.focus` alone sends nothing, so switching panes with Herdr keys is unverified (typing still takes ownership). Not tested with the real Rex.app.
