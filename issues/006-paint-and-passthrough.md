# Paint the first screen and pass output through

status: done
milestone: M1
depends: 005

- Raw mode on the outer terminal.
- Call `terminal.format` (`vt`, all `extra_*` flags), write it to stdout.
- Buffer stream output until the reply arrives, to avoid the control/data race.
- Pass output through, removing Rex APC messages; act on `resize`, `theme`, `child_exited`.

Test with a plain shell first, then nvim.

**Outcome (2026-12-02):** `rex-herdr-cli attach <session> <block>` (src/attach.rs). Paints from `terminal.format` (vt, every extra except `extra_palette`, so the pane keeps Herdr's colours), then passes output through; output that arrives during the paint waits in a channel and is written after it. Tested in Herdr panes on the throwaway `rex-herdr-cli-test` session:
- Shell: typed command and its output match `rex capture` line for line.
- Re-attach while nvim runs: nvim's alternate screen, line numbers and status line repaint exactly (the vt output turns on `?1049h` and the program's mouse/paste/focus modes before drawing).
- `child_exited` prints one dim line; on exit, modes a program left on are reset.
Bug found and fixed: Tokio's stdin kept the process alive after SIGTERM until the next key; stdin is now read on a plain thread and `attach` exits explicitly.

**Bug found in `rex-local` testing (2026-12-02), fixed:** terminal queries (DA1, DECRQM, XTVERSION, colour queries…) passed through to Herdr, which answered them; the answers came back on stdin and were typed into the program, e.g. `^[[?62;22c` in the shell after nvim quit. Rex's own terminal already answers every query (`tools/term-probe.py` run inside Rex with no client), so `attach` now removes queries from the output before Herdr sees them (src/queries.rs, split-at-every-byte tests). This also stops programs reading the laptop clipboard through Herdr with `OSC 52 ; ?`. Rex gives no answer to OSC 11 (background colour) while no theme is set; see spec open question 17.
