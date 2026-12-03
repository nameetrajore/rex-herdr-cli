# Backlog

One file per issue: `NNN-short-name.md`. Each file starts with:

```
status: open | doing | done | dropped
milestone: setup | M1 | M2 | M3 | M4 | decision
depends: NNN, NNN   (optional)
```

Mark an issue done by changing its status and adding a short **Outcome** with what was verified. Design lives in `docs/SPEC.md`; issues link to its sections instead of repeating them.

## Checks

`tools/m1-check.sh` runs the M1 end-to-end checks where Rex terminals live, in a pane of the `rex-local` Herdr machine, against a throwaway Rex session `m1-check-<n>` that it kills when it ends. It uses `tools/headless-viewer.sh` (a Herdr client on a pseudo-terminal) because Herdr only sizes panes of a session someone is viewing. Run it after changes to `attach`; it should end with `0 failed`.

`tools/agent-check.sh` checks agent detection (issue 017) in its own Herdr session and Rex session, both `rh-agent-check`, so it doesn't touch `rex-local`.

`tools/keys-check.sh` checks the keybindings that call Rex (issue 020) in its own Herdr session `rh-keys`, with a Rex session `rh-keys-<n>`; it doesn't need rex-local.

`tools/m4-check.sh [local|mbp|dev|<address>]...` checks `attach`, `sync` and reconnects against remote Rex servers (issue 013), with Rex sessions `rh-m4-<n>` and Herdr sessions `rh-m4-<server>` it deletes at the end. `tools/attach-bench.py [server]` measures echo latency and heavy output.

**Open follow-ups (2026-12-03):** split ratio dragged in Herdr occasionally reverted by sync (m3 "split ratio changed in Herdr reaches Rex", ~2 in 17 runs; echo-handling race); keybinding choice (README "Keybindings"); Rex.app ownership hand-off not tested by a person; dragged-file upload (issue 019); Ctrl+C latency on slow links.
