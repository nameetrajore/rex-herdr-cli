# Show Rex in its own Herdr machine, locally too

status: done
milestone: setup

Each Rex server gets its own Herdr session, shown as a machine in the sidebar of the normal `default` session. `sync` owns that whole session; `default` is never touched.

For the local Rex server, Herdr machines are SSH-only, so `rex-local` is an SSH host whose `ProxyCommand` starts a private `sshd -i` as the user. Nothing listens on a port, and the system sshd, `~/.ssh/authorized_keys` and `~/.ssh/known_hosts` are unchanged.

- Keys and `sshd_config`: `~/.config/rex-herdr/ssh/` (own host key, own login key).
- `Host rex-local` block in `~/.ssh/config` (backed up to `~/.ssh/config.bak-rex-local-<date>` first).
- `herdr machine add rex-local --label rex-local --remote-session rex-local`.

**Outcome (2026-12-02):** `ssh rex-local` logs in over the pipe (`SSH_CONNECTION` is `UNKNOWN`, no network). `herdr machine status` reports `rex-local` reachable; Herdr connects with its own ControlMaster. The `rex-local` session currently has Herdr's default `~` workspace. `ssh dev` unaffected. Not yet checked: how it looks in the sidebar, and terminal passthrough through the machine view (003).

**Undo:** `herdr machine remove rex-local`, `herdr --session rex-local server stop`, delete the `Host rex-local` block and `~/.config/rex-herdr/ssh/`.

**Update (2026-12-02):** the `rex-local` Herdr server is now started by Herdr's machine connection or by `sync` (via `systemd-run`), whichever comes first.
