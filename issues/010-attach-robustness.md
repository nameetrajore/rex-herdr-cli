# Attach robustness

status: done
milestone: M1
depends: 006

- Resume the data stream after a drop (RESUME handshake, 60 s window).
- Exit cleanly on close code 4000 (block closed).
- Always restore the outer terminal, including on panic.

M1 is done when attach works with a running nvim and a running pi: correct first screen, mouse, resize, Super+C/V, OSC 52 out.

**Outcome (2026-12-02):**
- Resume: `attach` resumes a dropped stream with its token and byte count, retrying until Rex's resume window (60 s) runs out. Tested with `rex-herdr-cli dump --test-resume`, which drops the connection without a close frame after 1 s: the resume kept the same nonce, and input typed during the 1.5 s gap appeared right after the resume point.
- Block closed: closing the block with `block.close` while attached → close 4000 → `attach` exits 0 and the pane is back at its shell with modes reset.
- Terminal restored on SIGTERM, SIGHUP (pane closed) and panic.
- Not done: after the resume window expires, `attach` exits with an error instead of starting over with a fresh repaint. `sync` (M2) can restart it; revisit then. A Rex server restart is untested on purpose: it would disturb the live sessions.
