# Clipboard and paste

status: done
milestone: M1
depends: 008, 003

- `clipboard_written` → `wl-copy` (nvim `"+y`).
- Bracketed paste from the outer terminal → `paste` block event (Super+V).
- Dragged file path: forward as a normal paste for a local server. Remote upload is 013.

Blocker found in 003: panes in the `rex-local` Herdr session have no `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` or D-Bus, because `herdr machine add` started that server through the private sshd. `wl-copy` fails there. Fix: start the `rex-local` server from the desktop session (systemd user unit with the graphical environment) so the machine reuses it, or have `attach` find the Wayland socket itself.

**Outcome (2026-12-02):**
- `clipboard_written` → `wl-copy` (src/desktop.rs). Copies too large for the event are read with `clipboard_read` in parts. Missing `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY` and D-Bus address are filled in from `/run/user/<uid>`, so it works in `rex-local` panes without a systemd unit. Tested from that pane: an OSC 52 copy inside Rex reached the laptop clipboard; a 300 KB copy arrived byte-identical.
- Paste: raw stdin is enough. The program's `?2004h` passes through to Herdr, which then brackets pastes; `key-echo` inside Rex received `ESC[200~pasted line one ESC[201~`. Rex's `paste` block event isn't needed.
- Dragged files: Herdr pastes a path (for images, a temp copy; issue 003). For a local Rex server the path works as is. Remote upload stays in 013.
- Also: `title_changed` → OSC 2 on the pane, `bell` → BEL (spec open question 16). Notifications not yet.
