#!/usr/bin/env bash
# End-to-end M2 checks for `rex-herdr-cli sync`: changes made in Rex must show up
# in the `rex-local` Herdr session. After each change, waits until
# `rex-herdr-cli verify` reports that Herdr matches Rex.
#
# Uses a fresh throwaway Rex session and runs `sync --only` on it, so sessions
# in use elsewhere (e.g. on another computer) are never taken over. Rex.app clients
# attached to the server will see the test session come and go.
set -uo pipefail
cd "$(dirname "$0")/.."
BIN=$PWD/target/debug/rex-herdr-cli
# tools/local.env (not in git) may set REX_HERDR_TEST_SESSION, the Herdr
# session the checks use (default rex-local, as tools/install.sh makes it).
[ ! -f tools/local.env ] || . tools/local.env
HS=${REX_HERDR_TEST_SESSION:-rex-local}
# The Herdr CLI on that session: through the saved SSH machine of that name
# if there is one (as on the author's laptop), else directly (as in
# tools/contained-test.sh).
if herdr machine list 2>/dev/null | awk -F'\t' -v s="$HS" '$2 == s {f = 1} END {exit !f}'; then
  HT="--machine $HS"
else
  HT="--session $HS"
fi
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
wait_for() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done; }

# One sync per Herdr session (src/sync.rs `lock`): fail fast if one runs.
LOCK=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr/sync-$HS.lock
if [ -e "$LOCK" ] && ! flock -n "$LOCK" true; then
  echo "a rex-herdr-cli sync owns Herdr session $HS ($LOCK is locked; rex-herdr-cli-sync@$HS.service?); stop it first"; exit 2
fi
LABEL=m2-check-$RANDOM
SID=$(rex new "$LABEL" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
log=$(mktemp /tmp/m2-sync.XXXX.log)
viewer_started=
if ! [ -f "${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer/pid" ]; then
  tools/headless-viewer.sh start "$HS" 160 48 >/dev/null; viewer_started=1
fi
setsid "$BIN" sync --herdr-session "$HS" --only "$SID" > "$log" 2>&1 < /dev/null &
SYNC=$!
cleanup() {
  kill "$SYNC" 2>/dev/null
  rex session kill "$SID" >/dev/null 2>&1
  [ -n "$viewer_started" ] && tools/headless-viewer.sh stop
}
trap cleanup EXIT
echo "Rex session $LABEL (${SID: -6}), sync pid $SYNC, log $log"

verify() { "$BIN" verify --herdr-session "$HS" --only "$SID" > /tmp/m2-verify.txt 2>&1; }
converge() { # converge <description>
  if wait_for 15 verify; then ok "$1"; else bad "$1"; sed 's/^/      /' /tmp/m2-verify.txt; fi
}
blocks() { "$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[]|\"\(.label) \(.block_id)\""; }
block() { blocks | awk -v l="$1" '$1==l {print $2}'; }
api() { rex api call "$1" "$2" >/dev/null; }
split() { # split <anchor-label> <direction> <new-label>
  rex split -s "$SID" -b "$(block "$1")" --split "$2" --label "$3" --shell none -- bash --norc --noprofile -i >/dev/null
}

converge "initial projection: workspace, tab, pane"
api session.set_block_label "{\"session_id\":\"$SID\",\"block_id\":\"$(blocks | awk '{print $2; exit}')\",\"label\":\"a\"}"
split a right b;                          converge "split right"
panes() { herdr $HT pane list | jq -r '[.result.panes[].pane_id]|sort|join(" ")'; }
before=$(panes)
api session.resize_pane "{\"session_id\":\"$SID\",\"direction\":\"horizontal\",\"before_block_id\":\"$(block a)\",\"after_block_id\":\"$(block b)\",\"ratio\":0.3}"
                                          converge "ratio change"
[ "$(panes)" = "$before" ] && ok "ratio change kept the panes (no rebuild)" || bad "ratio change rebuilt the tab"
split b below c;                          converge "nested split below"
rex window rename -s "$SID" one first >/dev/null 2>&1 || api session.set_window_label "{\"session_id\":\"$SID\",\"window_id\":\"$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").view.windows[0].window_id")\",\"label\":\"first\"}"
                                          converge "window renamed"
rex window new -s "$SID" second --shell none -- bash --norc --noprofile -i >/dev/null
                                          converge "new window becomes a tab, in order"
# Without a label, Rex calls it `Window <8 hex>`; its tab is named after
# its terminal (verify checks that name). tools/m3-check.sh checks titles.
rex window new -s "$SID" --focus=false --shell none -- bash --norc --noprofile -i >/dev/null
                                          converge "window without a label: tab named after its terminal"
rex zoom -s "$SID" -b "$(block c)" --on >/dev/null;  converge "zoom on"
rex zoom -s "$SID" -b "$(block c)" --off >/dev/null; converge "zoom off"

# Ownership (who takes the size, and when) is tested by tools/own-check.sh.

api block.close "{\"session_id\":\"$SID\",\"block_id\":\"$(block b)\"}"; converge "block closed"
rex api call com.superlogical.terminal.write "{\"session_id\":\"$SID\",\"block_id\":\"$(block c)\",\"args\":{\"data\":\"exit\\r\"}}" >/dev/null
                                          converge "program exits, block goes"
api session.set_label "{\"session_id\":\"$SID\",\"label\":\"$LABEL-renamed\"}"; converge "session renamed"
second=$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").view.windows[]|select(.label==\"second\").window_id")
api session.close_window "{\"session_id\":\"$SID\",\"window_id\":\"$second\"}"; converge "window closed"

rex session kill "$SID" >/dev/null 2>&1
gone() { ! herdr $HT workspace list | jq -e ".result.workspaces[]|select(.label|startswith(\"$LABEL\"))" >/dev/null; }
wait_for 10 gone && ok "session destroyed → workspace closed" || bad "session destroyed → workspace closed"

if grep -q -i -E 'error|failed' "$log"; then
  bad "sync log has errors:"; sed 's/^/      /' "$log"
else ok "sync log clean"; fi
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
