# `rex-herdr-cli ls`: first control-protocol client

status: done
milestone: M1
depends: 001, 002

Connect to `/api/control` (`rex.control.v1`), send `hello` (api_revision 29), handle `welcome`, list sessions, windows and blocks. Spec §3.3, §10.

**Outcome (2026-12-02):** `rex-herdr-cli ls [--json]` (src/control.rs, src/rex.rs, src/ls.rs) lists sessions, windows, the split tree with ratios, floating layers, detached blocks, and each terminal's size and owner. Tested against the local server: a session with two windows, both blocks 177×63 owned by Rex.app on the MacBook Pro. Socket lookup falls back to `/run/user/<uid>` when `XDG_RUNTIME_DIR` is unset.
