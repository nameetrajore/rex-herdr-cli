# Herdr keybindings that call Rex

status: done
milestone: M3
depends: 012

M3 turns Herdr actions into Rex calls from Herdr's events, so an action taken while sync restarts is missed and undone. Add commands for Herdr keybindings that call Rex themselves: split, close pane, new tab, close tab. Bind them for Rex's Herdr sessions only, never `default`, if Herdr allows it.

**Outcome (2026-12-02):**
- `rex-herdr-cli pane split right|down`, `pane close`, `tab new`, `tab close` (src/keys.rs): read the focused pane from `$HERDR_ACTIVE_PANE_ID` / `$HERDR_SOCKET_PATH` (Herdr passes them to `[[keys.command]]`), its block and server from the pane's `attach` command line, make the Rex call (after `session.attach`) and focus the new pane or tab once sync shows it. In any other pane they do Herdr's own action through its API. Errors show as Herdr notifications.
- Scoping, measured on Herdr 0.9.5 in throwaway sessions (a client with a private `$XDG_STATE_HOME` machine list): `$HERDR_CONFIG_PATH` picks a server's config, but the client's config decides what a key does. A key the client binds to a built-in runs it regardless of the server; a key it binds to a command runs the pane server's command for that key, or nothing if the server has none; unbound keys go to the server's bindings. So the usual split and close keys can't be taken over for Rex's sessions alone. They have to go in the person's own config, and then Herdr machines without the commands (`dev`) lose those keys. A built-in and a command on the same key: the built-in wins (`herdr config check` reports it).
- Not applied (decided with the orchestrator): README has the config change, its caveat, and the safer alternative of extra keys. `rex-herdr-cli keys herdr-config` prints a person's config with the five actions moved to commands, for review.
- `tools/keys-check.sh`: 27/27. It covers config validity (a fixture and the person's own config), Herdr's own actions in a plain pane, each key in attach panes with Rex and Herdr checked, focus of the new pane and tab, and a split while sync is stopped that shows up once it runs again.
