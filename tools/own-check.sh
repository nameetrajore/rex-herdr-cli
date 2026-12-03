#!/usr/bin/env bash
# Ownership policy checks for panes `sync` creates (`attach --own focus`,
# docs/SPEC.md §7): they must not take a block another device owns until the
# Herdr window gains focus on that pane, and the other device gets it back by
# typing. "Another device" is a second `rex-herdr-cli attach --own start` on its
# own 50x20 pseudo-terminal, so no real Rex.app is involved.
#
# Then the pane's screen while other devices of other sizes own a block
# running tools/pinned-tui.py (drawn like pi), and after the pane takes it
# back: it must match Rex's screen, clipped to the pane while the sizes
# differ.
#
# Uses its own Herdr session rh-own-check, deleted at the end, so a person's
# Herdr window on the checks' usual session can't send focus events to the panes.
set -uo pipefail
cd "$(dirname "$0")/.."
BIN=$PWD/target/debug/rex-herdr-cli NAME=rh-own-check
# tools/local.env (not in git) may set REX_HERDR_TEST_SESSION, the Herdr
# session the checks use (default rex-local, as tools/install.sh makes it).
[ ! -f tools/local.env ] || . tools/local.env
HS=${REX_HERDR_TEST_SESSION:-rex-local}
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
wait_for() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done; }
# This script may itself run inside Herdr: talk to our session only.
CLEAN=(env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID)

# A sync on $HS would mirror the test session there too.
LOCK=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr/sync-$HS.lock
if [ -e "$LOCK" ] && ! flock -n "$LOCK" true; then
  echo "a rex-herdr-cli sync owns Herdr session $HS ($LOCK is locked; rex-herdr-cli-sync@$HS.service?); stop it first"; exit 2
fi
herdr session list | grep -q "^$NAME " && { echo "Herdr session $NAME exists; delete it first"; exit 2; }
(cd /tmp && setsid "${CLEAN[@]}" herdr --session $NAME server </dev/null >/dev/null 2>&1 &)
wait_for 10 test -S "$HOME/.config/herdr/sessions/$NAME/herdr.sock" || { echo "Herdr server didn't start"; exit 2; }
# A native workspace must survive starting sync, even if it isn't mirrored.
native_info=$(python3 tools/herdr-call.py $NAME workspace.create '{"label":"leftover","cwd":"/tmp"}')
native=$(jq -r .workspace.workspace_id <<< "$native_info")
native_pane=$(jq -r .root_pane.pane_id <<< "$native_info")
"${CLEAN[@]}" herdr --session "$NAME" pane run "$native_pane" 'sleep 180' >/dev/null
native_busy() {
  python3 tools/herdr-call.py "$NAME" pane.process_info "{\"pane_id\":\"$native_pane\"}" | jq -e '.process_info.foreground_processes[] | select(.name == "sleep")' >/dev/null
}
wait_for 5 native_busy || { echo "native test process did not start"; exit 2; }
tmp=$(mktemp -d)
SID=$(rex new "own-check-$RANDOM" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
A=$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[0].block_id")
rex split -s "$SID" -b "${A: -6}" --split right --label b --shell none -- bash --norc --noprofile -i >/dev/null
B=$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[]|select(.label==\"b\").block_id")
owner() { rex api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$A\"}" | jq -r '.owner // "none"'; }
size()  { rex api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$A\"}" | jq -r '"\(.columns)x\(.rows)"'; }

# The other device.
mkfifo "$tmp/other"
setsid env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH \
  bash -c "exec 3<>'$tmp/other'; exec script -q -c 'stty cols 50 rows 20; exec $BIN attach $SID $A' /dev/null <&3 >/dev/null 2>&1" \
  </dev/null >/dev/null 2>&1 &
OTHER=$!
cleanup() {
  kill "${SYNC:-}" 2>/dev/null; kill -- -"$OTHER" 2>/dev/null
  for o in ${DEVICES:-}; do kill -- -"$o" 2>/dev/null; done
  VIEWER=$NAME tools/headless-viewer.sh stop
  rex session kill "$SID" >/dev/null 2>&1; rm -rf "$tmp"
  "${CLEAN[@]}" herdr --session $NAME session stop $NAME >/dev/null 2>&1
  wait_for 5 bash -c "! herdr session list | grep -q '^$NAME .*running'"
  herdr session delete $NAME >/dev/null 2>&1
  rm -f "$HOME/.local/state/rex-herdr-cli/hidden-$NAME.json"
}
trap cleanup EXIT
wait_for 5 bash -c "[ \"\$($(declare -f owner); SID=$SID A=$A; owner)\" != none ]"
other=$(owner)
[ "$(size)" = 50x20 ] && ok "other device owns A at 50x20" || bad "other device owns A at 50x20 (got $(size))"

# sync with nobody viewing its Herdr session: must not take A.
setsid "$BIN" sync --only "$SID" --herdr-session $NAME > "$tmp/sync.log" 2>&1 < /dev/null &
SYNC=$!
sleep 6
[ "$(owner)" = "$other" ] && ok "sync start, nobody viewing: A stays with the other device" || bad "sync took A at start"
b=$(rex api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$B\"}" | jq -r '"\(.columns)x\(.rows) \(.owner // "none")"')
[ "$b" = "80x24 none" ] && ok "sync start, nobody viewing: unowned B keeps its size, no owner" || bad "sync changed unowned B: $b"

if python3 tools/herdr-call.py "$NAME" workspace.get "{\"workspace_id\":\"$native\"}" >/dev/null; then
  ok "sync preserves the native workspace running a program"
else
  bad "sync closed the native workspace"
fi
# Viewing the session, Herdr window focused on A's pane: A comes over.
mirror=$(python3 tools/herdr-call.py "$NAME" workspace.list | jq -r --arg native "$native" '.workspaces[] | select(.workspace_id != $native) | .workspace_id')
python3 tools/herdr-call.py "$NAME" workspace.focus "{\"workspace_id\":\"$mirror\"}" >/dev/null
VIEWER=$NAME tools/headless-viewer.sh start $NAME 160 48 >/dev/null
V=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer-$NAME/in
printf '\033[I' > "$V"
export SID A
export -f owner size
if wait_for 5 bash -c '[ "$(owner)" != '"$other"' ]'; then ok "Herdr window focused on the pane: it takes A ($(size))"
else bad "Herdr window focused on the pane: it takes A"; fi

# Typing on the other device gives it back.
printf 'echo typed-on-other\r' > "$tmp/other"
wait_for 5 bash -c '[ "$(owner)" = '"$other"' ] && [ "$(size)" = 50x20 ]' \
  && ok "typing on the other device takes A back (50x20)" || bad "typing on the other device takes A back"

# Switching away from the Herdr window and back takes it again.
printf '\033[O' > "$V"; sleep 0.5; printf '\033[I' > "$V"
wait_for 5 bash -c '[ "$(owner)" != '"$other"' ]' \
  && ok "Herdr window regains focus: the pane takes A again" || bad "Herdr window regains focus: the pane takes A again"

# --- the pane's screen while the block has another device's size ----------
rex window new -s "$SID" render --focus=false --shell none -- python3 "$PWD/tools/pinned-tui.py" >/dev/null
C=$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[]|select(.block_id!=\"$A\" and .block_id!=\"$B\").block_id")
R() { python3 tools/herdr-call.py $NAME "$@"; }
pane_of() { # the Herdr pane showing block $1
  local t; for t in $(R tab.list '{}' | jq -r '.tabs[].tab_id'); do
    R layout.export "{\"tab_id\":\"$t\"}" | jq -r --arg b "$1" '.. | objects | select(.type=="pane" and ((.command // [])|last) == $b) | .pane_id'
  done
}
wait_for 10 bash -c "[ -n \"\$($(declare -f R pane_of); NAME=$NAME; pane_of $C)\" ]"
PC=$(pane_of "$C")
sleep 1.5 # attach ignores focus-ins in its first second (FOCUS_SETTLE)
prect=$("${CLEAN[@]}" herdr --session $NAME pane layout --pane "$PC" | jq -r ".result.layout.panes[]|select(.pane_id==\"$PC\").rect|\"\(.width) \(.height)\"")
read -r PW PH <<<"$prect"
csize() { rex api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$C\"}" | jq -r '"\(.columns)x\(.rows)"'; }
# Compare the pane with the bottom of Rex's screen, clipped to the pane. A
# clipped line overwrites the pane's last column, so that one isn't compared
# while the sizes differ.
same_screen() {
  sleep 2
  "${CLEAN[@]}" herdr --session $NAME pane read "$PC" --source visible > "$tmp/pane"
  rex capture -s "$SID" -b "$C" > "$tmp/rex"
  python3 - "$tmp/pane" "$tmp/rex" "$PW" "$PH" "$(csize)" <<'EOF'
import sys
pane, rex, w, h, size = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
cut = w if size == f"{w}x{h}" else w - 1
def rows(path, n):
    ls = [l[:cut].rstrip() for l in open(path).read().rstrip("\n").split("\n")[-n:]]
    while ls and not ls[-1]:
        ls.pop()
    return ls
p, r = rows(pane, h), rows(rex, h)
for i, (a, b) in enumerate(zip(p, r)):
    if a != b:
        print(f"  row {i + 1}: pane {a[-30:]!r}, rex {b[-30:]!r}")
        break
sys.exit(p != r)
EOF
}
device() { # device <cols> <rows>: another device that takes C at that size
  mkfifo "$tmp/dev$1x$2"
  setsid "${CLEAN[@]}" bash -c "exec 3<>'$tmp/dev$1x$2'; exec script -q -c 'stty cols $1 rows $2; exec $BIN attach --own start $SID $C' /dev/null <&3 >/dev/null 2>&1" \
    </dev/null >/dev/null 2>&1 &
  DEVICES="${DEVICES:-} $!"
  wait_for 5 bash -c "[ \"\$($(declare -f csize); SID=$SID C=$C; csize)\" = $1x$2 ]"
  printf 'x' > "$tmp/dev$1x$2" # output drawn for that size
}
take_c() {
  R pane.focus "{\"pane_id\":\"$PC\"}" >/dev/null
  printf '\033[O' > "$V"; sleep 0.5; printf '\033[I' > "$V"
  wait_for 5 bash -c "[ \"\$($(declare -f csize); SID=$SID C=$C; csize)\" = ${PW}x${PH} ]"
}
take_c && same_screen && ok "render: the pane owns C at ${PW}x${PH}, screens match" || bad "render: the pane owns C at ${PW}x${PH}, screens match ($(csize))"
for size in "$PW $((PH + 5)) taller" "$((PW + 3)) $PH wider"; do
  read -r w h what <<<"$size"
  device "$w" "$h"
  same_screen && ok "render: a $what device owns C (${w}x${h}): the pane shows its screen clipped" \
    || bad "render: a $what device owns C (${w}x${h}): the pane shows its screen clipped"
  take_c && same_screen && ok "render: the pane takes C back from the $what device: screens match" \
    || bad "render: the pane takes C back from the $what device: screens match ($(csize))"
done

echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
