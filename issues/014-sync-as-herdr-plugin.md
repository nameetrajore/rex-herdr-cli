# Decide: `sync` as a Herdr plugin or a standalone daemon

status: done
milestone: decision

Herdr sessions: `sync` owns one dedicated Herdr session per Rex server, shown as a machine (018). Herdr 0.9.5 also has workflow plugins (`herdr plugin link`, plugin-owned panes, actions). A plugin would let Herdr start and stop `sync`. `attach` stays a plain binary either way. Read Herdr's plugin docs and decide before M2.

## Research (2026-12-02), Herdr 0.9.5 plugin docs

- `[[startup]]` hooks are "one-shot initialization commands rather than supervised daemons": run once per server start, not restarted on crash, and processes surviving server exit aren't protected from cleanup.
- Installed and linked plugins, and their enabled state, are global to the user and active in every Herdr session. A `sync` plugin would start in `default` too, against the one-session-per-Rex-server design (018).
- Plugins can expose actions (bindable to keys), event hooks, and plugin panes (popup/overlay/split).

**Recommendation:** `sync` is a standalone process run by a systemd user unit, one per Rex server (`rex-herdr-cli-sync@rex-local.service`). The unit:
- starts the `rex-local` Herdr server itself (`herdr --session rex-local server`) inside the graphical session, so panes get the desktop environment (the 003 problem, now also worked around in `attach`);
- restarts `sync` on failure;
- leaves `herdr machine add rex-local …` to find an already running server.
A small Herdr plugin can come later for key-bound actions only (e.g. "detach instead of close", "list detached blocks" as a popup pane).

Decision needed from the owner.

**Decision (2026-12-02, owner):** go with the recommendation: `sync` is a standalone process under a systemd user unit, one per Rex server; a Herdr plugin only later, for key-bound actions.
- Implemented: `systemd/rex-herdr-cli-sync@.service`. The planned separate Herdr-server unit was dropped (it raced Herdr's own machine connection; see 011).
