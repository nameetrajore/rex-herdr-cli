# rex-herdr-cli

Shows Rex sessions natively in [Herdr](https://herdr.dev) on Linux. A Rex
session becomes a Herdr workspace, a window a tab, and a terminal block a pane
you can type in. Rex is the source of truth: Herdr shows what Rex has, and
layout changes you make in Herdr are sent to Rex as API calls, then Herdr
follows Rex's events.

Rex has no Linux client, only the server. rex-herdr-cli is that client, using
Herdr as the window manager.

**Status: experimental.** Linux only. It uses Rex's API, which is in beta and
may change under it. Most of it was written by AI coding agents (see the
end), and it has been tested by its author only, on a few machines.

```
Rex server (local socket or wss://)        Herdr session rex-<name>
-----------------------------------        ------------------------
session "work"                       ->    workspace "work"
  window "editor"                    ->      tab "editor"
    split 60/40                      ->        split 60/40
      terminal block (nvim)          ->          pane: rex-herdr-cli attach work <block>
      terminal block (pi)            ->          pane: rex-herdr-cli attach work <block>
```

A window without a label (Rex calls it `Window 89abcdef`) gets a tab named as
Rex.app names it: after its focused terminal's title, such as `π - brain`, else
the program running there. Renaming the tab in Herdr gives the window that
label; renaming it to nothing takes the label away again.

Each Rex server gets its own Herdr session (`rex-local`, `rex-mbp`, ...),
shown as a machine in the sidebar of your normal Herdr session. One
`rex-herdr-cli sync` daemon per server keeps it in step.

Design and decisions: [docs/SPEC.md](docs/SPEC.md). Notes for coding agents and
how to run the checks: [AGENTS.md](AGENTS.md). Backlog: [issues/](issues/).

## Requirements

- Linux with a systemd user manager (`systemctl --user` works). The sync unit
  starts with `graphical-session.target`, i.e. when you log in to a desktop;
  for a machine without one see "Headless servers" below.
- Herdr 0.9.5 (the only version tested), on `PATH`.
- A Rex server speaking API revision 17 to 29: the local one at
  `/run/user/$UID/rex/server.sock`, or remote ones over Tailscale (`wss://`).
- A recent stable Rust via rustup (edition 2024; built with 1.100), and a C
  compiler and linker (`cc`; Debian/Ubuntu `build-essential`, Arch
  `base-devel`).
- OpenSSH client and server binaries (`ssh`, `ssh-keygen`, `sshd`). Only the
  `sshd` program is used, run as you; the system SSH service is not needed.
  Note that on Debian and Ubuntu installing `openssh-server` also enables and
  starts that service; `sudo systemctl disable --now ssh` turns it off again
  if you don't want it.
- `wl-copy` (Wayland) for copying out of Rex terminals.

## Install

From a checkout of this repository (the systemd unit is linked from it, so
keep it in place):

```sh
export PATH=$HOME/.cargo/bin:$HOME/.local/bin:$PATH
tools/install.sh --dry-run          # list missing requirements and the steps, change nothing
tools/install.sh                    # the local Rex server as Herdr session rex-local
tools/install.sh --server local=local --server mbp=studio.tail1234.ts.net
```

`--server NAME=ADDRESS` gives the Herdr session `rex-NAME`; ADDRESS is `local`
or any `-S` value (below). Without `--server` it is `local=local`. The script
can be run again: it only changes what is missing or different. It first
checks every requirement and stops, changing nothing, if any is missing.

Why an SSH host: Herdr shows other Herdr sessions in its sidebar only as
*machines*, and a machine is always reached over SSH. Each Rex server gets
its own Herdr session (so `sync` can own it without touching your
`default` session), and to show that session in your normal Herdr window
it has to be an SSH machine, even though it runs on this computer. Instead
of opening a port or using the system sshd, `rex-local` is an entry in
`~/.ssh/config` whose `ProxyCommand` starts `sshd -i` as you, with its own
config and keys, talking over the pipe ssh gives it. Nothing listens on the
network, and nothing needs root.

Steps:

1. `cargo install --locked --path . --root ~/.local` (binary in `~/.local/bin`).
2. A private SSH host `rex-local`: host and login keys plus an `sshd_config` in
   `~/.config/rex-herdr/ssh/`, and a `Host rex-local` block in `~/.ssh/config`
   (added only if absent, after copying the file to
   `~/.ssh/config.bak-rex-local-<date>`). Its `ProxyCommand` runs
   `sshd -i` as you over a pipe: nothing listens on a port, and the system
   sshd, `~/.ssh/authorized_keys` and `~/.ssh/known_hosts` are not touched.
3. Links `systemd/rex-herdr-cli-sync@.service` into `~/.config/systemd/user/`. The
   link points into this checkout, so keep it where it is.
4. Per server: `~/.config/rex-herdr-cli/rex-NAME.env` (`REX_SERVER=ADDRESS`, or
   just a comment for `local`), `herdr machine add rex-local --label rex-NAME
   --remote-session rex-NAME` if that machine is missing, and
   `systemctl --user enable` + `restart` of `rex-herdr-cli-sync@rex-NAME.service`
   (the restart picks up a new binary).

Then open your normal Herdr session: the `rex-NAME` machines appear in the
sidebar. Check with `systemctl --user status 'rex-herdr-cli-sync@*'` and
`rex-herdr-cli verify --herdr-session rex-NAME`.

## Commands

Every command takes `-S, --server <SERVER>`, or `$REX_SERVER`: `unix:///path`,
an absolute socket path, `wss://host[:port]`, `https://host[:port]` or a bare
`host[:port]` such as `studio.tail1234.ts.net`. Default: the local server.
`rex-herdr-cli <command> --help` has the details.

- `rex-herdr-cli ls [--json]`: list sessions, windows, layouts and blocks.
- `rex-herdr-cli attach <session> <block> [--own start|focus]`: show a Rex terminal
  in this terminal, interactively (keys, mouse, paste, resize, clipboard).
  Session by label or ID; block by label, ID, or its last 6 hex digits.
  `--own start` (default) takes the terminal's size like `tmux attach`;
  `--own focus` is what `sync` uses (see Ownership).
- `rex-herdr-cli sync [--herdr-session rex-local] [--only SESSION]...`: mirror
  the server into a Herdr session and turn layout changes made there into Rex
  calls. Use a dedicated Herdr session. Startup cleans up old bridge panes
  and idle shells, but leaves native panes running a foreground program alone.
  Normally run by the systemd unit. `--only` mirrors just some sessions (ID,
  label, or a label glob such as `'rh-*'`; `$REX_HERDR_ONLY` takes a
  comma-separated list, e.g. in a unit's env file), for testing. Only one
  `sync` can run per Herdr session (a lock in `$XDG_RUNTIME_DIR/rex-herdr/`).
- `rex-herdr-cli verify [--herdr-session ...] [--only SESSION]...`: compare Herdr
  with Rex; exit 0 if they match, 1 and a list of differences if not.
- `rex-herdr-cli hidden [--herdr-session ...]`: list Rex sessions hidden from
  Herdr.
- `rex-herdr-cli unhide <session> [--herdr-session ...]`: mirror a hidden session
  again (sync picks it up within seconds).
- `rex-herdr-cli dump <session> <block> [--secs 3] [--out FILE]`: record a block's
  raw stream and report how it splits. Read-only; for debugging.
- `rex-herdr-cli pane split right|down`, `rex-herdr-cli pane close`, `rex-herdr-cli tab new`,
  `rex-herdr-cli tab close`, `rex-herdr-cli keys herdr-config`: for Herdr keybindings
  (see Keybindings).

## Several Rex servers

One Herdr session and one sync unit per server. The unit instance name is the
Herdr session; its server goes in `~/.config/rex-herdr-cli/<herdr-session>.env`:

```sh
echo REX_SERVER=studio.tail1234.ts.net > ~/.config/rex-herdr-cli/rex-mbp.env
herdr machine add rex-local --label rex-mbp --remote-session rex-mbp
systemctl --user enable --now rex-herdr-cli-sync@rex-mbp.service
```

(`tools/install.sh --server mbp=studio.tail1234.ts.net` does the same.) All
Herdr sessions run on this machine and are reached through `rex-local`; only
the Rex connection is remote. Remote Rex servers are reached with Rex's own
Tailscale access, not SSH. Connections ping every 15 s; after a drop, `attach`
and `sync` reconnect and resume instead of exiting (retrying every few
seconds, every 30 s or so after 3 minutes), and the pane title says
`reconnecting` meanwhile.

To mirror only some sessions of a server, say test sessions, add
`REX_HERDR_ONLY=rh-*` to its env file.

### Headless servers

`systemd/rex-herdr-cli-sync-headless@.service` runs sync on a machine without a
desktop (it starts at boot with lingering, `loginctl enable-linger`, instead
of with `graphical-session.target`). install.sh doesn't set it up; link it
into `~/.config/systemd/user/` and enable `rex-herdr-cli-sync-headless@rex-NAME`
by hand. To see that Herdr session from another computer, add the server as a
normal SSH machine there: `herdr machine add <ssh-host> --label rex-NAME
--remote-session rex-NAME`.

## What Herdr actions do in Rex

| In Herdr | In Rex |
| --- | --- |
| Close a pane | closes the block (final, no undo) |
| Close a tab | closes the window (final, no undo) |
| Close a workspace | nothing: the session is **hidden** and keeps running; `rex-herdr-cli hidden` lists, `rex-herdr-cli unhide <session>` brings it back |
| Split right / down | new split beside that pane's block |
| New tab | new window |
| New workspace | new session with the workspace name and one shell (local Rex uses the requested working directory) |
| Rename tab / workspace | renames the window / session |
| Drag a split | resizes the Rex split |
| Zoom | zooms the block |
| Move a tab / workspace | moves the window / session |
| Swap two panes, move a pane within its session | swaps / moves the blocks |
| Anything else (pane to another session or a new tab, extra shells) | nothing: logged, and Rex's layout restored |

Changes made in Rex (Rex.app, `rex` CLI, other clients) show up in Herdr. Focus
is not shared: Herdr keeps its own focused tab and pane. When sync is unsure
whether an event came from you, it makes no Rex call and restores Rex's
layout. Stopping sync changes nothing in Rex. SPEC §5 has the full rules.

## Keybindings that call Rex (optional, not set up by install.sh)

**Caveat first.** These keys can't be limited to Rex's Herdr sessions: they
go in your own `~/.config/herdr/config.toml`. A Herdr machine whose server
doesn't have the same commands, such as your `dev` machine, then does
nothing for those keys: split, close and new tab would stop working there.
The safe alternative is to bind the commands to extra keys your config
doesn't use (say `prefix+alt+|`), and keep Herdr's own split and close keys.

Why: sync turns what you do in Herdr into Rex calls by reading Herdr's
events, so an action taken while sync restarts is missed and undone. These
commands call Rex themselves and sync then shows the result:

- `rex-herdr-cli pane split right|down`: a new Rex block beside the focused one,
  focused in Herdr once sync shows it.
- `rex-herdr-cli pane close`: closes the focused pane's Rex block.
- `rex-herdr-cli tab new`: a new Rex window in that session, its tab focused.
- `rex-herdr-cli tab close`: closes the Rex window of the focused tab.

Herdr runs them with the focused pane in `$HERDR_ACTIVE_PANE_ID`; they read
its `rex-herdr-cli attach` command line for the server, session and block. In
any other pane (your `default` session, placeholder panes) they do Herdr's
own action through its API, so the same keys keep working there. Errors show
as a Herdr notification.

Why your own config: measured on Herdr 0.9.5, the config of the Herdr client
decides what a key does. A key it binds to a built-in action runs that
action whatever the pane's server says; a key it binds to a command runs the
command the pane's server binds to that key, or nothing if it has none. The
local `rex-local` session reads the same config.toml, so it has the
commands too.

To set it up, review what changes, then copy it over and reload both
sessions:

```sh
rex-herdr-cli keys herdr-config --bin ~/.local/bin/rex-herdr-cli > /tmp/herdr-rex.toml
diff ~/.config/herdr/config.toml /tmp/herdr-rex.toml
cp ~/.config/herdr/config.toml ~/.config/herdr/config.toml.before-rex-keys
cp /tmp/herdr-rex.toml ~/.config/herdr/config.toml
herdr server reload-config
herdr --session rex-local server reload-config
```

For a config with tmux-like keys, the change is: in `[keys]`,

```toml
split_horizontal = ""   # was "prefix+minus"
split_vertical = ""     # was "prefix+|"
close_pane = ""         # was ["prefix+x", "alt+esc"]
new_tab = ""            # was "prefix+c"
close_tab = ""          # was "prefix+&"
```

and at the end of the file:

```toml
[[keys.command]]
key = "prefix+|"
type = "shell"
command = "~/.local/bin/rex-herdr-cli pane split right"

[[keys.command]]
key = "prefix+minus"
type = "shell"
command = "~/.local/bin/rex-herdr-cli pane split down"

[[keys.command]]
key = "prefix+x"
type = "shell"
command = "~/.local/bin/rex-herdr-cli pane close"

[[keys.command]]
key = "alt+esc"
type = "shell"
command = "~/.local/bin/rex-herdr-cli pane close"

[[keys.command]]
key = "prefix+c"
type = "shell"
command = "~/.local/bin/rex-herdr-cli tab new"

[[keys.command]]
key = "prefix+&"
type = "shell"
command = "~/.local/bin/rex-herdr-cli tab close"
```

For the safe alternative, keep the `[keys]` lines as they are and use free
keys in the commands. Undo: copy `config.toml.before-rex-keys` back and run
the two `reload-config` commands. `tools/keys-check.sh` checks all of this
in a throwaway Herdr session.

## Starting a project

Create a workspace in the project's directory, or create it directly in Rex
with `rex new --cwd /path/to/project project`. The Rex session keeps its
creation name; `cd` does not rename it. If Herdr shows its own fallback shell
after the last Rex workspace disappears, create a **new workspace** rather
than starting work in that shell. A native Herdr terminal is not visible in Rex.

To make a Rex session's sidebar label follow `cd`, pass `--follow-cwd` with
its full `session:…` ID (see `rex ls --json`) to `sync`. For a systemd sync,
set `REX_HERDR_FOLLOW_CWD=session:…` in that instance's service environment
and restart it. Both accept a comma-separated list of full IDs. This replaces
manual labels while enabled, but only when the session has one terminal in
one window. Sessions not listed keep their names.

## Ownership (terminal size)

A Rex terminal has one size, set by the client that owns it. Panes that sync
creates run `attach --own focus`: they claim a block only if nobody owns it,
and take it when you focus the pane in a focused Herdr window or type in it.
Another device takes it back the same way. So the screen you are using gets
the size, and starting sync doesn't resize terminals on other devices. A
manual `rex-herdr-cli attach` takes ownership at start.

## Agent detection

Herdr sees `rex-herdr-cli attach` as each pane's process, so `attach` reports the
agent itself (`pane.report_agent`), for any program, from what Rex reports
about the block:

- The agent is the foreground process (or a parent) whose name matches one of
  Herdr's agent manifests.
- Its state comes from the program's own OSC 7501 status when it sends one
  (pi, Claude Code, opencode); otherwise from Herdr's screen rules for that
  agent (e.g. codex).
- Any other program that sends OSC 7501 shows under the name it reports.

Agents in Rex then appear in Herdr's sidebar and `herdr agent list` with their
state. Nothing needs installing inside Rex.

## Known limits

- Dragging a file into a pane pastes its local path; for a remote server the
  file isn't uploaded yet (issue 019).
- Floating blocks are not mirrored. Non-terminal blocks (file browsers,
  tunnels) show a placeholder pane saying to open them in Rex.app.
- Closing a pane or tab can't be undone (Rex only offers undo to clients that
  joined the session; sync doesn't).
- A Herdr action in the first seconds after sync starts, or while its Herdr
  connection is down, is missed and undone (unless it comes from the
  keybindings above).
- Workspaces and tabs made in Herdr get Herdr's default labels (`~`, `2`).
- Rex host labels (`hosts.list`) aren't accepted as `-S` values; use the
  address.
- Programs can't read the clipboard through OSC 52 (Rex doesn't pass the
  query on); paste from the outer terminal instead.
- Herdr only sizes panes of a session someone is viewing.
- On slow links, Ctrl+C waits for output Rex has already queued (seconds on a
  35 ms link with heavy output).
- `herdr agent prompt` into a Rex pane is untested.
- Not yet checked: whether a repaint after re-attach duplicates scrollback,
  and what survives a Rex server restart.
- Tested with Herdr 0.9.5 and Rex API revisions 17, 24 and 29 only.

## Upgrading from `rex-herdr`

Install the new binary with `cargo install --locked --path . --root ~/.local`.
Before starting any renamed unit:

1. Stop and disable the old instance (`rex-herdr-sync@NAME.service` or
   `rex-herdr-sync-headless@NAME.service`).
2. Copy any `NAME.env` from `~/.config/rex-herdr/` to `~/.config/rex-herdr-cli/`
   so the unit keeps using the same Rex server. Copy `hidden-*.json` from the
   old state directory (`~/.local/state/rex-herdr/` by default) to the sibling
   `rex-herdr-cli/` directory so hidden sessions stay hidden.
3. Link or copy the matching new template into `~/.config/systemd/user/`,
   run `systemctl --user daemon-reload`, and enable and start the new instance.
   Keep the same Herdr session name (`NAME`). Check it with
   `rex-herdr-cli verify --herdr-session NAME`.
4. Replace the executable name in any custom keybinding commands. Once no
   existing unit or pane uses the old binary, remove the old unit template
   and run `cargo uninstall --root ~/.local rex-herdr` if Cargo managed it.

Do not run the old uninstall script as part of the upgrade: it removes shared
Herdr machines and the `rex-local` SSH setup. The private SSH keys and sync
lock path intentionally keep their old names.

## Uninstall

```sh
tools/uninstall.sh --dry-run
tools/uninstall.sh            # keep the rex-local keys and hidden-session lists
tools/uninstall.sh --purge    # remove those too
```

It disables and stops every `rex-herdr-cli-sync@*` unit, removes the unit link,
the Herdr machines on `rex-local` and the env files, stops those Herdr
sessions, runs `cargo uninstall`, and removes the `Host rex-local` block from
`~/.ssh/config` (after a backup). Rex sessions are not touched.

## Related projects

- [yycholla/herdr-rex-bridge](https://github.com/yycholla/herdr-rex-bridge):
  Rex servers in the sidebar of the Herdr desktop app (herdr-core), with
  native terminals. rex-herdr-cli targets the Herdr terminal app instead.
- [elonnzhang/Herdrex](https://github.com/elonnzhang/Herdrex): the other
  direction, a Herdr server served as a Rex host, so Rex.app shows Herdr.
- [tornikegomareli/herdr2rex](https://github.com/tornikegomareli/herdr2rex):
  moves Herdr workspaces into Rex once.
- [nikok6/herdr-mirror](https://github.com/nikok6/herdr-mirror): mirrors
  remote Herdr servers into the local Herdr sidebar (Herdr to Herdr).
- [musingfox/herdr-osc7501](https://github.com/musingfox/herdr-osc7501):
  reports Herdr's pane agent status to the outer terminal (Rex) as OSC 7501.

## How it was made and tested

Most of the code, tests and docs were written by AI coding agents (Claude in
Pi), directed and reviewed by a person; AI-written commits say so in their
message. It is tested by end-to-end scripts in `tools/` that run against a
real Rex server and Herdr with throwaway sessions: `m1-check.sh` (attach),
`m2-check.sh` (one-way sync), `own-check.sh` (ownership), `m3-check.sh`
(Herdr actions to Rex), `agent-check.sh` (agent detection) and `m4-check.sh`
(remote servers, older API revisions, reconnects), plus `cargo test`. The
install scripts were tested in a throwaway `HOME` with stubbed `herdr`,
`systemctl` and `cargo`, and from scratch in an Ubuntu 26.04 container (real
Herdr and `rex-local`, stubbed `systemctl`). See AGENTS.md before running the
checks: some need the production sync stopped.

The same checks run isolated in a container, which is safer:

```sh
tools/contained-test.sh            # all suites, one at a time
tools/contained-test.sh m2 m3      # some: m1 m2 own m3 agent keys m4
```

It builds rex-herdr-cli in a Debian image (rootless podman, or
`CONTAINER_CMD=docker`) and runs the suites with the container's own two
Rex servers, Herdr, user, `HOME` and runtime dir, and no network. Only the
host's `rex` and `herdr` binaries (`REX_BIN`, `HERDR_BIN`) and Rex's
terminfo entries are mounted, read-only. It prints each suite's counts and
exits 1 if any check failed. What differs from the host:

- m4's "remote" server is a second Rex server on another Unix socket, so
  wss://, TLS and Tailscale are not covered, nor older API revisions.
- pi and `systemd-run` are stand-ins (`tools/contained/stubs/`): a program
  named pi reporting OSC 7501, and a `systemd-run` that just starts the
  command. Real pi and transient units are not covered.
- No Wayland: m1 checks that a copy reaches the Herdr client as OSC 52
  instead of checking the clipboard.

CI can't run these: Rex is a closed beta, licensed as proprietary (its Arch
package says `Licenses: Proprietary`) with no redistribution terms, so it
can't be put in an image or fetched by CI. The image holds no Rex; don't
push it anywhere.

## License

Apache-2.0, see [LICENSE](LICENSE).
