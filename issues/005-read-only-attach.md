# Read-only attach and snapshot boundary

status: done
milestone: M1
depends: 004

`session.attach` → `data.connect` ticket → `/api/data` HELLO/WELCOME. Dump the raw stream to a file and confirm the snapshot always ends at the first `resize` message with our nonce. If it doesn't, Plan A fails here: stop and reconsider. Spec §8.

**Outcome (2026-12-02):** `rex-herdr-cli dump <session> <block>` (src/data.rs handshake, src/stream.rs splitter with byte-by-byte split tests). Confirmed on two blocks: the stream starts with `GHOSTSNP`, and the snapshot ends exactly at the first `resize` carrying our nonce.
- Test shell (`rex-herdr-cli-test`, 80×24, no owner): 3,146-byte snapshot, then `resize`, then live program output as plain VT (colours, `?2004h`, `?2031h`, Kitty `=5u` mode changes).
- pi in a test session (177×63, owned by Rex.app on the Mac): 38,193-byte snapshot, then `resize`, then `theme` (full palette), as the docs say.
Plan A's boundary holds. Dump is read-only and closes with 1000.
