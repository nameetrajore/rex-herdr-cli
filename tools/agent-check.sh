#!/usr/bin/env bash
# End-to-end check that `attach` shows what runs in its Rex terminal as the
# Herdr pane's agent (src/agent.rs): a program reporting OSC 7501, pi
# (reports OSC 7501 itself), and an agent known only by Herdr's screen rules.
#
# Uses its own Herdr session and Rex session, both named rh-agent-check, and
# deletes them at the end. Doesn't touch rex-local.
#
#   tools/agent-check.sh            # all checks
#   SKIP_PI=1 tools/agent-check.sh  # skip pi (slow to start)
set -uo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD BIN=$REPO/target/debug/rex-herdr-cli NAME=rh-agent-check
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
check() { local name=$1; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }
wait_for() { # wait_for <seconds> <command...>
  local end=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done
}
# This script may itself run inside Herdr: talk to our session only.
CLEAN=(env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID)
R() { python3 tools/herdr-call.py $NAME "$@"; }
H() { "${CLEAN[@]}" herdr --session $NAME "$@"; }
send() { rex send -s $NAME "$1"; }
# "<agent> <state>" for our pane, or nothing.
agent() { R agent.list '{}' | jq -r ".agents[]|select(.pane_id==\"$P\")|\"\(.agent) \(.agent_status)\""; }
is() { [ "$(agent)" = "$1" ]; }
export NAME; export -f R agent is

# --- setup ------------------------------------------------------------------
herdr session list | grep -q "^$NAME " && { echo "Herdr session $NAME exists; delete it first"; exit 2; }
rex ls 2>/dev/null | grep -q "^$NAME " && { echo "Rex session $NAME exists; kill it first"; exit 2; }
(cd /tmp && setsid "${CLEAN[@]}" herdr --session $NAME server </dev/null >/dev/null 2>&1 &)
wait_for 10 test -S "$HOME/.config/herdr/sessions/$NAME/herdr.sock" || { echo "Herdr server didn't start"; exit 2; }
VIEWER=$NAME tools/headless-viewer.sh start $NAME 160 48 >/dev/null
rex new $NAME --window one --shell none -c /tmp -- bash --norc --noprofile -i >/dev/null
SID=$(rex api call session.list '{}' | jq -r ".sessions[]|select(.label==\"$NAME\").session_id")
BID=$(rex api call session.list_blocks "{\"session_id\":\"$SID\"}" | jq -r '.blocks[0].block_id')
cleanup() {
  rex kill $NAME >/dev/null 2>&1
  VIEWER=$NAME tools/headless-viewer.sh stop
  H session stop $NAME >/dev/null 2>&1 || herdr session stop $NAME >/dev/null 2>&1
  wait_for 5 bash -c "! herdr session list | grep -q '^$NAME .*running'"
  herdr session delete $NAME >/dev/null 2>&1
}
trap cleanup EXIT
wait_for 10 bash -c "[ -n \"\$(R pane.list '{}' | jq -r '.panes[0].pane_id // empty')\" ]"
P=$(R pane.list '{}' | jq -r '.panes[0].pane_id'); export P
echo "Rex block ${BID: -6} in $NAME, Herdr pane $P in session $NAME"
H pane run "$P" "$BIN attach $SID $BID" >/dev/null
wait_for 10 bash -c "R pane.process_info '{\"pane_id\":\"$P\"}' | grep -q rex-herdr-cli" || bad "attach started"
check "a shell is no agent" bash -c '[ -z "$(agent)" ]'

# --- any program reporting OSC 7501 -------------------------------------------
send "$REPO/tools/status-reporter.sh rh-check"$'\n'
sleep 1
send $'working building\n'
check "OSC 7501 working → rh-check working"   wait_for 5 is "rh-check working"
send $'blocked need a password\n'
check "OSC 7501 blocked → rh-check blocked"   wait_for 5 is "rh-check blocked"
send $'done\n'
check "OSC 7501 done → rh-check idle"         wait_for 5 is "rh-check idle"
send $'\x04'
check "program exits → released"              wait_for 5 bash -c '[ -z "$(agent)" ]'

# --- an agent known by Herdr's screen rules ---------------------------------
# A stand-in for codex (which reports no OSC 7501): a process named codex
# under codex's trust prompt, which Herdr's codex manifest calls blocked.
send $'clear; printf \'> You are in /tmp\\n\\nDo you trust the contents of this directory?\\n\'; (exec -a codex sleep 60)\n'
check "codex by screen rules → codex blocked" wait_for 8 is "codex blocked"
send $'\x03'
check "codex exits → released"                wait_for 5 bash -c '[ -z "$(agent)" ]'

# --- pi ---------------------------------------------------------------------
if [ -z "${SKIP_PI:-}" ]; then
  send $'pi --no-session\n'
  check "pi → pi idle"                        wait_for 20 is "pi idle"
  # Restarting attach picks up what already runs.
  for pid in $(pgrep -x rex-herdr-cli); do
    tr '\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -q "attach $SID $BID" && kill "$pid"
  done
  check "attach exits → released"             wait_for 5 bash -c '[ -z "$(agent)" ]'
  H pane run "$P" "$BIN attach $SID $BID" >/dev/null
  check "attach started under pi → pi idle"   wait_for 10 is "pi idle"
  send $'/quit\r'
  check "pi quits → released"                 wait_for 10 bash -c '[ -z "$(agent)" ]'
fi

echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
