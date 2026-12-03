# Make agents inside Rex visible to Herdr

status: done
milestone: M1
depends: 008

Herdr detects agents (pi, Claude) by the pane's process. In a Rex pane that process is `rex-herdr-cli attach`, so the agent doesn't appear in `herdr agent list`, has no idle/working status, and can't be reached with `herdr agent prompt` (which the cross-machine setup in AGENTS.md relies on).

- Check what Herdr sees for a pane running `rex-herdr-cli attach` (`herdr pane process_info`, `herdr agent list`).
- Try reporting the agent from `attach` with Herdr's `pane.report_agent`, using Rex's `title_changed` events or the block's process info. Find out what Herdr needs for status and prompting to work.

Spec open question 10; scenario "Herdr agent status" in `docs/rex-vs-herdr.html`.

**Outcome (2026-12-02, superseded below):**
- Cause: pi's Herdr integration needs `HERDR_SOCKET_PATH` / `HERDR_PANE_ID`, which a pi started by Rex doesn't have, and Herdr sees only `rex-herdr-cli` as the pane's process. Herdr does accept `pane.report_agent` for a pane from any process.
- Fix: `integrations/pi/rex-herdr-cli-agent-state.ts` (active only with `REX_BLOCK` set and `HERDR_ENV` unset, TUI mode) writes `ESC ] 7737 ; rex-herdr-cli-agent ; {"agent":"pi","state":…} BEL` to `/dev/tty` on agent start/settle, UI prompts (blocked), every 5 s, and `gone` on quit. `attach` strips it from the stream and reports to Herdr (src/herdr.rs). It travels in the terminal stream, so it works for remote Rex servers too.
- Tested in a `default` pane attached to `rex-herdr-cli-test`: Herdr lists the pane as `pi` `idle`; a prompt showed `working` within 1 s then `done`; `/quit` released it; after `kill -9` of pi, `attach` released it after 15 s of silence.
- Pitfalls found: pi intercepts `process.stdout.write` from extensions (write to `/dev/tty` instead); `pane.release_agent` needs a `seq` above the last report's or Herdr ignores it.
- Not done: installing the extension globally (`ln -s <checkout>/integrations/pi/rex-herdr-cli-agent-state.ts ~/.pi/agent/extensions/`) is left to the owner. `herdr agent prompt` through attach is untested end to end (it is bracketed paste + Enter, which attach passes through). Other agents (Claude) would need their own small integration. Any program in the Rex terminal can print the sequence and set the pane's agent label.

**Outcome (2026-12-02, supersedes the pi extension):** detection is now general, for any program, with no plugin inside Rex (src/agent.rs, SPEC §3.1). `integrations/pi/` and the OSC 7737 relay are gone.
- Rex pushes what we need as block events on `attach`'s control connection: `process_changed` (foreground process; also sent when a stream starts) and `program_status_changed` / `program_status_removed` (OSC 7501). Revisions 17 (dev) and 24 (MacBook) have them too, so nothing is polled.
- The foreground process (or a parent) is matched against Herdr's agent names from `server.agent_manifests` plus the `aliases` line of each manifest file. pi, Claude Code and opencode report OSC 7501 themselves; codex doesn't.
- Herdr, tested on a throwaway session: once anything reports a pane's agent, Herdr takes the state from reports only (a reported `working` stays while the screen says idle; reporting `unknown` leaves it `unknown`). So for an agent without OSC 7501, `attach` asks Herdr's own screen rules with `agent.explain` on its pane, once a second while output arrives, and reports the result. `HERDR_AGENT=<agent>` on the pane's process would make Herdr read the screen itself, but it is fixed when the process starts.
- Verified with `tools/agent-check.sh` (own Herdr session `rh-agent-check`, 11 checks): an OSC 7501 reporter (working, blocked, done → idle, exit → released), a codex stand-in at codex's trust prompt (blocked, by Herdr's codex manifest), pi (idle; `attach` restarted under a running pi; `/quit` releases). By hand: claude shows `claude idle` (its own OSC 7501, `app=claude-code`); real codex at its hooks prompt shows `codex idle`, the same as Herdr gives codex run natively; one trivial pi prompt showed `working` then `idle`.
- Pitfall: after Herdr itself detected an agent in a pane (e.g. via `HERDR_AGENT`) and it exited, Herdr ignores `report_agent` for that agent name in that pane from any source. Not a problem for `attach` panes, where Herdr never detects an agent itself.
- Not done: `herdr agent prompt` through `attach` is still untested end to end. Pane titles are only forwarded on `title_changed`, so title-based screen rules see no title until the program sets one after `attach` starts.
