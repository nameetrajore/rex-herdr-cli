# rex-herdr-cli: notes for coding agents

rex-herdr-cli shows Rex sessions natively in Herdr: a Rex session becomes a Herdr
workspace, a window a tab, a terminal block a pane. Rex is the source of
truth. Read `docs/SPEC.md` before changing behaviour; the backlog is in
`issues/` (one file per issue, with `status:`, `milestone:` and `depends:`
headers and an **Outcome** note when done).

## Layout

- `src/attach.rs`: `rex-herdr-cli attach <session> <block>`, run inside a Herdr
  pane. Paints a Rex terminal block, forwards input, size, ownership
  (`--own start|focus`), clipboard, focus and resume.
- `src/agent.rs`: what runs in the block, reported as the pane's Herdr agent
  (foreground process, OSC 7501 status, Herdr's screen rules).
- `src/sync.rs`, `src/sync/twoway.rs`: `rex-herdr-cli sync`, the daemon that
  mirrors Rex into one Herdr session and turns Herdr actions into Rex calls.
  `rex-herdr-cli verify` compares the two and exits 1 on any difference.
- `src/control.rs`, `src/data.rs`, `src/stream.rs`, `src/rex.rs`: the Rex
  control and data protocols, `unix://` and `wss://` endpoints, API revisions
  17 to 29, reconnects. `src/herdr.rs`: the Herdr socket client.
- `src/hidden.rs`: sessions hidden by closing their workspace in Herdr.
- `src/keys.rs`: `rex-herdr-cli pane …` / `tab …` for Herdr keybindings that call
  Rex directly, and `keys herdr-config`.
- `systemd/rex-herdr-cli-sync@.service`: one unit per Herdr session; a remote
  server goes in `~/.config/rex-herdr-cli/<session>.env` as `REX_SERVER=...`.
- `tools/`: end-to-end checks and test helpers; `tools/contained/` runs
  them in a container (`tools/contained-test.sh`).

## Reference docs

- Rex API: `curl --unix-socket /run/user/$UID/rex/server.sock http://rex/llms.txt`
  (rev 29). Remote servers serve the same at `https://<node>/llms.txt`.
- Herdr API schema: `herdr api schema` (Herdr 0.9.5).
- Herdr events carry no origin: sync's own changes look exactly like a
  person's. Read the echo rules in SPEC §5 before touching `twoway.rs`.

## Build and test

```sh
export PATH=$HOME/.cargo/bin:$PATH   # rustup's cargo is not on PATH
cargo fmt && cargo build && cargo test && cargo clippy
```

rustfmt rewrites code: re-read a file before a text-replacement edit. Run
`cargo build` before testing binaries; the checks use `target/debug/rex-herdr-cli`.

Prefer running the end-to-end checks in a container, isolated from this
machine's Rex and Herdr (README "How it was made and tested"; needs no
production sync stopped):

```sh
tools/contained-test.sh            # all suites; or e.g. tools/contained-test.sh m3
```

Run on the host, they use the live Rex server and Herdr and need the
production sync stopped (see Safety rules). Host checks, run **one at a
time**, never in parallel:

```sh
tools/m1-check.sh    # attach
tools/m2-check.sh    # one-way sync
tools/own-check.sh   # size ownership (own Herdr session rh-own-check)
tools/m3-check.sh    # two-way sync
tools/agent-check.sh # agent detection (own Herdr session rh-agent-check)
tools/m4-check.sh    # remote servers and reconnects (own Herdr sessions rh-m4-*)
tools/keys-check.sh  # keybindings that call Rex (own Herdr session rh-keys)
```

They create throwaway Rex sessions, run `sync --only <id>` against the Herdr
session `$REX_HERDR_TEST_SESSION` (default `rex-local`), and use
`tools/headless-viewer.sh` so panes get real sizes. `tools/herdr-call.py`
makes raw Herdr API calls. A person's Herdr window can view that session too:
checks that depend on focus events or the host terminal's colours
(own-check, m1's OSC 11 check) use their own throwaway Herdr session instead.
`m4-check.sh` runs against the remote servers named in
`$REX_HERDR_TEST_SERVERS` (e.g. `tools/m4-check.sh local mbp dev`) in its own
Herdr sessions. Both variables can go in `tools/local.env`, which is not in
git and holds this machine's values. `REX_HERDR_TEST_DROP_EVERY=<s>` makes rex-herdr-cli drop its Rex
connections that long after opening them, `REX_HERDR_TEST_DROP_FRESH=1`
reconnects as a new client. `tools/attach-bench.py [server]` measures echo
latency and heavy output through `attach`.

## Safety rules

These protect real work. Breaking one can close someone's terminals.

- The production sync runs as `rex-herdr-cli-sync@<session>.service`, where
  `<session>` is the one the checks use. Stop it before end-to-end checks
  and start it again after; never run two syncs on one Herdr session.
- Never touch the Herdr session `default`.
- Only create, change or kill Rex sessions you made for a test, named
  `rh-*` or by the check scripts. Read-only calls on other sessions are fine.
  On remote Rex servers (other computers), use only `rh-*` sessions.
- Never run `sync` without `--only` outside production.
- Kill processes with `pgrep -x` / `pkill -x rex-herdr-cli`, never `pkill -f`
  (it matches your own shell).
- No `sudo`, and no changes to Rex server settings, SSH or Tailscale
  configuration without asking the user.
- When in doubt, sync must not call Rex: a missed user action is acceptable,
  a wrongly closed block is not.

## Conventions

- Small commits, one per issue or fix at least. Mark AI-written commits in
  the body, e.g. `Drafted with Claude (claude-opus-5-5) in Pi.`
- Agent and program detection must work for any program, not one agent:
  use what Rex reports about the block (foreground process, program status),
  not per-agent plugins.
- Write docs and messages plainly and briefly.
