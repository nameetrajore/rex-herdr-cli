# M4: multiple servers over Tailscale

status: done
milestone: M4
depends: 012

- `wss://` to remote Rex nodes; run `rex server tailscale enable` on `dev`; confirm the MacBook's node name.
- Upload dragged files with `upload_begin` over `rex.data.bytes.v1`. (Moved to issue 019.)
- Decide: server config file vs Rex's `hosts.list`, and one Herdr view vs one per server (open questions 1–2).
- Reconnect instead of exiting when a connection drops.
- Measure keystroke latency and heavy output, local vs remote.

**Outcome (2026-12-02):**
- Servers: nothing to enable. dev already serves Rex over Tailscale (API revision 17), as do the MacBook Pro (24) and the laptop (29). See SPEC §4.
- `-S`/`$REX_SERVER` takes `unix://`, `wss://`, `https://` or a bare `host[:port]` for every command; TLS via rustls with the web's roots. Decided: no config file and no `hosts.list`; each `sync` unit names its server in `~/.config/rex-herdr-cli/<herdr-session>.env`; one Herdr session per server. `sync` puts `-S` on its panes' command lines.
- API revisions 17 to 29 (SPEC §10): the only shape rex-herdr-cli uses that differs is `tiled_zoomed_block_id` (missing in 17).
- Reconnects: the control connection reconnects with the reconnect token, data streams resume or start over, both ping every 15 s (40 s of silence is a drop). `attach` keeps its pane; `sync` keeps Herdr as it is and heals from a fresh read. If Rex didn't keep the client, both attach again. Forced in tests with `REX_HERDR_TEST_DROP_EVERY` (drops every connection without a close frame) and `REX_HERDR_TEST_DROP_FRESH=1` (reconnects as a new client). An idle `sync` over wss ran 75 s with no reconnects.
- `tools/m4-check.sh` (attach, sync, reconnects, in throwaway Herdr sessions `rh-m4-<server>`): local 28/28, MacBook 29/29, dev 29/29 (`tools/m4-check.sh local mbp dev`, 86 passed).
- Latency and throughput, `tools/attach-bench.py`, release build, attach on a pseudo-terminal (no Herdr), output `head -c 50000000 /dev/urandom | base64` (67–68 MB):

  | Server | TCP round trip | Echo median / p90 | Heavy output | attach CPU | Ctrl+C to prompt |
  | --- | --- | --- | --- | --- | --- |
  | local | – | 0.4 / 0.6 ms | 0.9 s, 76 MB/s | 0.23 s | 1.0 s |
  | MacBook (24) | 6.6 ms | 6.3 / 8.9 ms | 19.8 s, 3.4 MB/s | 0.45 s | 0.4 s |
  | dev (17) | 35 ms | 34 / 39 ms | 44.5 s, 1.5 MB/s | 0.6 s | 4.5 s |

  Echo is one round trip. Remote output is limited by the link, not attach: `rex cp` of a 20 MB file from the MacBook gets 3.8 MB/s (dev's Rex has no `fs` block for `rex cp`). The debug build is CPU-bound locally (54 MB/s, 1.4 s CPU); production uses the release build. Ctrl+C on dev waits for the ~6 MB Rex has already queued; dropping that backlog would need a repaint instead (not done).
- Not done: uploading dragged files to remote servers (issue 019); Rex host labels as `-S` values.
- Review fixes (2026-12-02, review of 43ffbbb): whole handshakes time out after 15 s (a link dying after the upgrade hung reconnects for good) and wss sockets use TCP keepalive; reconnect waits are jittered and grow to 30 s after 3 minutes offline; a fresh (non-resumed) reconnect clears ownership, and `attach` resizes only a block it owns; exited panes stay marked until their tab is rebuilt; a tab whose `attach` keeps exiting right after each build is rebuilt with growing waits (10 s to 5 min); `sync --only` takes label globs (`'rh-*'`, also `$REX_HERDR_ONLY`), so a remote unit can be limited to test sessions. `tools/m4-check.sh` adds a stalled handshake for `attach` and `sync` (`REX_HERDR_TEST_STALL_HANDSHAKE`) and `--only` globs. Final run: local 38/38, MacBook 39/39, dev 39/39 (116 passed).
