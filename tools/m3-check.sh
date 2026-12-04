#!/usr/bin/env bash
# End-to-end M3 checks for `rex-herdr-cli sync`: changes made in Herdr must
# become Rex calls, and changes sync makes itself (or `attach` exiting) must
# not. Acts as a person would through Herdr's socket API (tools/herdr-call.py;
# Herdr events carry no origin, so this is indistinguishable from keys or
# clicks), then waits for `rex-herdr-cli verify` and checks Rex's state.
#
# Uses a fresh throwaway Rex session and runs `sync --only` on it, so sessions
# in use elsewhere are never touched. Stop rex-herdr-cli-sync@<session>.service
# first: `sync` owns the whole Herdr session.
set -uo pipefail
cd "$(dirname "$0")/.."
BIN=$PWD/target/debug/rex-herdr-cli
# tools/local.env (not in git) may set REX_HERDR_TEST_SESSION, the Herdr
# session the checks use (default rex-local, as tools/install.sh makes it).
[ ! -f tools/local.env ] || . tools/local.env
HS=${REX_HERDR_TEST_SESSION:-rex-local}
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
check() { local d=$1; shift; if "$@"; then ok "$d"; else bad "$d"; fi; }
wait_for() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done; }
is() { local want=$1; shift; [ "$("$@")" = "$want" ]; }
all() { local c; for c in "$@"; do eval "$c" || return 1; done; }

# One sync per Herdr session (src/sync.rs `lock`): fail fast if one runs.
LOCK=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr/sync-$HS.lock
if [ -e "$LOCK" ] && ! flock -n "$LOCK" true; then
  echo "a rex-herdr-cli sync owns Herdr session $HS ($LOCK is locked; rex-herdr-cli-sync@$HS.service?); stop it first"; exit 2
fi

LABEL=m3-check-$RANDOM
NEW_LABEL=$LABEL-new
SID=$(rex new "$LABEL" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
log=$(mktemp /tmp/m3-sync.XXXX.log)
viewer_started=
if ! [ -f "${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer/pid" ]; then
  tools/headless-viewer.sh start $HS 160 48 >/dev/null; viewer_started=1
fi
start_sync() { setsid "$BIN" sync --herdr-session "$HS" --only "$SID" >> "$log" 2>&1 < /dev/null & SYNC=$!; }
start_sync
cleanup() {
  kill "$SYNC" 2>/dev/null
  rex session kill "$SID" >/dev/null 2>&1
  local other=${OTHER:-}; [ -n "$other" ] || other=$(rex api call session.list '{}' | jq -r ".sessions[]|select(.label==\"$NEW_LABEL\").session_id")
  [ -n "$other" ] && rex session kill "$other" >/dev/null 2>&1
  "$BIN" unhide --herdr-session "$HS" "$SID" >/dev/null 2>&1
  [ -n "$viewer_started" ] && tools/headless-viewer.sh stop
}
trap cleanup EXIT
echo "Rex session $LABEL (${SID: -6}), sync pid $SYNC, log $log"

# With REX_HERDR_DEBUG set, actions are logged with the times sync's log uses.
step() { [ -n "${REX_HERDR_DEBUG:-}" ] && echo "STEP $(date +%s.%N | cut -c8-14) $*" >&2; return 0; }
H() { case $1 in *.list|*.get|*.export|*.process_info) ;; *) step "$@" ;; esac; python3 -I tools/herdr-call.py $HS "$@"; }
verify() { "$BIN" verify --herdr-session "$HS" --only "$SID" > /tmp/m3-verify.txt 2>&1; }
converge() { # converge <description>
  if wait_for 15 verify; then ok "$1"; else bad "$1"; sed 's/^/      /' /tmp/m3-verify.txt; fi
}
view() { rex api call session.view "{\"session_id\":\"$SID\"}"; }
blocks() { "$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[]|select(.placement==\"placed\")|\"\(.label) \(.block_id)\""; }
block() { blocks | awk -v l="$1" '$1==l {print $2}'; }
nblocks() { blocks | wc -l; }
api() { step "$@"; rex api call "$1" "$2" >/dev/null; }
label_block() { api session.set_block_label "{\"session_id\":\"$SID\",\"block_id\":\"$1\",\"label\":\"$2\"}"; }
# Rex window <n>'s tiled layout with block labels, e.g. "(h a (v b c))".
layout() {
  local names; names=$(blocks | jq -R 'split(" ")|{(.[1]):.[0]}' | jq -s add)
  view | jq -r --argjson n "$names" --argjson w "$1" '
    def r: if .block_id then ($n[.block_id] // "?") else "(\(.split.direction[0:1]) \(.split.before|r) \(.split.after|r))" end;
    .windows[$w].layers[]|select(.kind=="tiled").layout|r' 2>/dev/null
}
windows() { view | jq -r '[.windows[].label]|join(",")'; }
ws() { H workspace.list | jq -r --arg l "$1" '.workspaces[]|select(.label==$l).workspace_id'; }
tabs() { H tab.list "{\"workspace_id\":\"$(ws "$WS_LABEL")\"}" | jq -r '.tabs[].tab_id'; }
pane_of() { # the Herdr pane showing a Rex block
  local t; for t in $(tabs); do
    H layout.export "{\"tab_id\":\"$t\"}" | jq -r --arg b "$1" '.. | objects | select(.type=="pane" and ((.command // [])|last) == $b) | .pane_id'
  done
}
tab_of() { H pane.get "{\"pane_id\":\"$(pane_of "$1")\"}" | jq -r .pane.tab_id; }
all_panes() { H pane.list "{\"workspace_id\":\"$(ws "$WS_LABEL")\"}" | jq -r '[.panes[].pane_id]|sort|join(" ")'; }
new_block() { comm -13 <(echo "$1" | sort) <(blocks | awk '{print $2}' | sort) | head -1; }
WS_LABEL=$LABEL

converge "initial projection"
# P0-2: only one sync per Herdr session. If the lock failed, this one would
# fight the first until `timeout` stops it.
second=$(timeout 10 "$BIN" sync --herdr-session "$HS" --only "$SID" 2>&1 < /dev/null); rc=$?
check "a second sync refuses to start" all '[ $rc = 1 ]' 'grep -q "another .rex-herdr-cli sync. owns" <<<"$second"'
label_block "$(blocks | awk '{print $2; exit}')" a
rex split -s "$SID" -b "$(block a)" --split right --label b --shell none -- bash --norc --noprofile -i >/dev/null
converge "Rex-side split rebuilds the tab"
check "  ...and closes no block (2 placed)" [ "$(nblocks)" = 2 ]

# Split right in Herdr: a new Rex block beside a, put in place without
# restarting the other panes.
before=$(blocks | awk '{print $2}')
pb=$(pane_of "$(block b)")
H pane.split "{\"target_pane_id\":\"$(pane_of "$(block a)")\",\"direction\":\"right\",\"focus\":true}" >/dev/null
wait_for 10 is 3 nblocks
c=$(new_block "$before"); [ -n "$c" ] && label_block "$c" c
converge "split right in Herdr"
check "  ...Rex has (h (h a c) b)" [ "$(layout 0)" = "(h (h a c) b)" ]
check "  ...pane b kept running" [ "$(pane_of "$(block b)")" = "$pb" ]

before=$(blocks | awk '{print $2}')
H pane.split "{\"target_pane_id\":\"$(pane_of "$(block b)")\",\"direction\":\"down\"}" >/dev/null
wait_for 10 is 4 nblocks
d=$(new_block "$before"); [ -n "$d" ] && label_block "$d" d
converge "split down in Herdr"
check "  ...Rex has (h (h a c) (v b d))" [ "$(layout 0)" = "(h (h a c) (v b d))" ]

# Ratio, zoom, renames.
t1=$(tab_of "$(block a)")
H layout.set_split_ratio "{\"tab_id\":\"$t1\",\"path\":[],\"ratio\":0.3}" >/dev/null
rex_ratio() { view | jq -r '.windows[0].layers[]|select(.kind=="tiled").layout.split.ratio*100|round'; }
wait_for 10 is 30 rex_ratio
check "split ratio changed in Herdr reaches Rex (0.3)" [ "$(rex_ratio)" = 30 ]
converge "  ...and Herdr matches"

zoomed() { view | jq -r '.windows[0].tiled_zoomed_block_id // "none"'; }
H pane.zoom "{\"pane_id\":\"$(pane_of "$(block c)")\",\"mode\":\"on\"}" >/dev/null
wait_for 10 is "$(block c)" zoomed
check "zoom in Herdr reaches Rex" [ "$(zoomed)" = "$(block c)" ]
converge "  ...and Herdr matches"
H pane.zoom "{\"pane_id\":\"$(pane_of "$(block c)")\",\"mode\":\"off\"}" >/dev/null
wait_for 10 is none zoomed
check "unzoom in Herdr reaches Rex" [ "$(zoomed)" = none ]

H tab.rename "{\"tab_id\":\"$t1\",\"label\":\"first\"}" >/dev/null
wait_for 10 is first windows
check "tab renamed in Herdr renames the Rex window" [ "$(windows)" = first ]
H workspace.rename "{\"workspace_id\":\"$(ws "$WS_LABEL")\",\"label\":\"$LABEL-r\"}" >/dev/null
WS_LABEL=$LABEL-r
session_label() { view | jq -r .label; }
wait_for 10 is "$LABEL-r" session_label
check "workspace renamed in Herdr renames the Rex session" [ "$(view | jq -r .label)" = "$LABEL-r" ]
converge "  ...and Herdr matches"

# New tab, tab order, swap.
H tab.create "{\"workspace_id\":\"$(ws "$WS_LABEL")\",\"label\":\"second\",\"focus\":true}" >/dev/null
wait_for 10 is first,second windows
check "new tab in Herdr makes a Rex window" [ "$(windows)" = first,second ]
converge "  ...shown with its attach"
e=$(view | jq -r '.windows[1].layers[]|select(.kind=="tiled").layout.block_id'); [ "$e" != null ] && label_block "$e" e
H tab.move "{\"tab_id\":\"$(tab_of "$e")\",\"insert_index\":0}" >/dev/null
wait_for 10 is second,first windows
check "tab moved in Herdr moves the Rex window" [ "$(windows)" = second,first ]
converge "  ...and Herdr matches"
H pane.swap "{\"source_pane_id\":\"$(pane_of "$(block a)")\",\"target_pane_id\":\"$(pane_of "$(block d)")\"}" >/dev/null
wait_for 10 is '(h (h d c) (v b a))' layout 1
check "panes swapped in Herdr swap the Rex blocks" [ "$(layout 1)" = "(h (h d c) (v b a))" ]
converge "  ...and Herdr matches"

# Move a pane to the other tab of the session: session.move_block.
H pane.move "{\"pane_id\":\"$(pane_of "$(block c)")\",\"destination\":{\"type\":\"tab\",\"tab_id\":\"$(tab_of "$e")\",\"split\":\"down\",\"target_pane_id\":\"$(pane_of "$e")\"}}" >/dev/null
wait_for 10 is '(v e c)' layout 0
check "pane moved to another tab moves the Rex block" [ "$(layout 0)" = "(v e c)" ]
converge "  ...and Herdr matches"
# A pane moved to a new tab: Rex can't, so sync restores.
n=$(nblocks)
H pane.move "{\"pane_id\":\"$(pane_of "$(block c)")\",\"destination\":{\"type\":\"new_tab\",\"workspace_id\":\"$(ws "$WS_LABEL")\"}}" >/dev/null
converge "pane moved to a new tab is undone"
check "  ...Rex unchanged" all '[ "$(layout 0)" = "(v e c)" ]' '[ "$(nblocks)" = "$n" ]'

# Close a pane in Herdr: block.close.
H pane.close "{\"pane_id\":\"$(pane_of "$(block d)")\"}" >/dev/null
wait_for 10 is "" block d
check "pane closed in Herdr closes the Rex block" [ -z "$(block d)" ]
converge "  ...and Herdr matches"

# Negative: an attach that dies is not a person closing its pane.
n=$(nblocks)
pid=$(H pane.process_info "{\"pane_id\":\"$(pane_of "$(block b)")\"}" | jq -r .process_info.shell_pid)
step "kill -9 attach of b"; kill -9 "$pid"
sleep 2
check "killed attach closes no Rex block" all '[ "$(nblocks)" = "$n" ]' '[ -n "$(block b)" ]'
converge "  ...and sync brings the pane back"

# Negative: every attach in a tab dies at once. The tab empties and Herdr
# closes it without a close event; its panes' closes may come in a later
# burst than their exits (review P1-4).
n=$(nblocks); w=$(windows)
pids=$(for x in a b; do H pane.process_info "{\"pane_id\":\"$(pane_of "$(block $x)")\"}" | jq -r .process_info.shell_pid; done)
step "kill -9 every attach in the tab of a and b"; kill -9 $pids
sleep 2
check "killing every attach in a tab closes no Rex block or window" all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'
converge "  ...and sync brings the tab back"

# Churn: the attaches of a tab exit right after every build. From the third
# build in a row sync waits (10 s at first) before building it again, then
# heal (every 30 s) builds it.
kill_tab_attaches() {
  local x p pids=
  for x in a b; do
    p=$(pane_of "$(block $x)"); [ -n "$p" ] || continue
    pids+=" $(H pane.process_info "{\"pane_id\":\"$p\"}" | jq -r .process_info.shell_pid)"
  done
  [ -n "${pids// }" ] && kill -9 $pids
}
n=$(nblocks); w=$(windows)
for k in 1 2 3 4; do
  grep -q 'exited right after the last' "$log" && break
  wait_for 15 verify && step "kill -9 every attach in the tab (build $k)" && kill_tab_attaches
  sleep 1.5
done
check "attaches exiting after every build: sync waits" wait_for 5 grep -q 'exited right after the last' "$log"
check "  ...closes no Rex block or window"         all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'
if wait_for 50 verify; then ok "  ...and builds the tab again after the wait"; else bad "  ...and builds the tab again after the wait"; sed 's/^/      /' /tmp/m3-verify.txt; fi

# Negative: a Rex-side close makes attach exit; nothing more closes.
api block.close "{\"session_id\":\"$SID\",\"block_id\":\"$(block c)\"}"
converge "Rex-side block close followed"
check "  ...closes nothing else (3 placed)" [ "$(nblocks)" = 3 ]

# Close a tab in Herdr: session.close_window.
H tab.close "{\"tab_id\":\"$(tab_of "$e")\"}" >/dev/null
wait_for 10 is first windows
check "tab closed in Herdr closes the Rex window" [ "$(windows)" = first ]
converge "  ...and Herdr matches"

# A window without a label: Rex calls it `Window <8 hex>`, and its tab is
# named after its terminal's title, else its program. Sync's own renames
# never reach Rex; a person's does, and then wins over the title.
gw=$(rex window new -s "$SID" --focus=false --shell none --json -- bash --norc --noprofile -i | jq -r .window_id)
GEN="Window ${gw: -8}"
wlabel() { view | jq -r --arg w "$gw" '.windows[]|select(.window_id==$w).label'; }
gb=$(view | jq -r --arg w "$gw" '.windows[]|select(.window_id==$w).focused_block_id')
gtab() { H tab.get "{\"tab_id\":\"$(tab_of "$gb")\"}" | jq -r .tab.label; }
title() { # title <text>...: set the terminal's title, once per argument
  local cmd='for t in'; cmd+=$(printf ' %q' "$@"); cmd+=$'; do printf "\\033]2;%s\\007" "$t"; sleep 0.05; done\r'
  api com.superlogical.terminal.write "$(jq -nc --arg s "$SID" --arg b "$gb" --arg d "$cmd" '{session_id:$s,block_id:$b,args:{data:$d}}')"
}
converge "window without a label: its tab"
check "  ...is named after its program (bash)" wait_for 10 is bash gtab
title my-title
check "  ...then after the title it sets" wait_for 10 is my-title gtab
title other-title
check "  ...and follows title changes" wait_for 10 is other-title gtab
title $(seq -f 'spin-%g' 1 30) settled
check "  ...and a title changing fast, to the last one" wait_for 10 is settled gtab
converge "  ...and Herdr matches"
sleep 1
check "  ...sync's renames leave the Rex window without a label" is "$GEN" wlabel
H tab.rename "{\"tab_id\":\"$(tab_of "$gb")\",\"label\":\"mine\"}" >/dev/null
check "tab of a window without a label renamed in Herdr labels the Rex window" wait_for 10 is mine wlabel
title after-rename
sleep 2
check "  ...and the label wins over the title" all 'is mine gtab' 'is mine wlabel'
converge "  ...and Herdr matches"
H tab.rename "{\"tab_id\":\"$(tab_of "$gb")\",\"label\":\"\"}" >/dev/null
check "tab renamed to nothing in Herdr: the Rex window goes back to no label" wait_for 10 is "$GEN" wlabel
check "  ...and the tab to the title" wait_for 10 is after-rename gtab
converge "  ...and Herdr matches"

# Negative: stopping sync closes nothing in Rex, nor does starting it again.
n=$(nblocks); w=$(windows)
kill "$SYNC"; wait "$SYNC" 2>/dev/null
sleep 1
check "stopping sync closes nothing in Rex" all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'
step "start sync"; start_sync
# Herdr still shows the old mirror, so wait for the new sync to be running.
started() { [ "$(grep -c 'rex-herdr-cli sync: mirroring' "$log")" = 2 ]; }
wait_for 15 started
converge "restarted sync rebuilds the workspace"
check "  ...and closes nothing in Rex" all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'

# P0-1: the Herdr server restarts while sync runs. A new server numbers
# workspaces, tabs and panes from the start again, so sync must forget every
# old ID and rebuild before acting on any event.
n=$(nblocks); w=$(windows)
step "herdr server stop"
env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID \
  herdr --session $HS server stop >/dev/null 2>&1
restarted() { grep -q 'into the new Herdr server' "$log"; }
wait_for 40 restarted
check "Herdr server restart: sync rebuilds on the new server" restarted
if [ -n "$viewer_started" ]; then # the viewer's client went with the server
  tools/headless-viewer.sh stop; tools/headless-viewer.sh start $HS 160 48 >/dev/null
fi
converge "  ...and Herdr matches"
check "  ...and closes nothing in Rex" all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'
check "  ...and leaves the window without a label" is "$GEN" wlabel
H pane.close "{\"pane_id\":\"$(pane_of "$(block a)")\"}" >/dev/null
wait_for 10 is "" block a
check "  ...then a pane closed in Herdr closes exactly its block" \
  all '[ -z "$(block a)" ]' '[ -n "$(block b)" ]' '[ "$(nblocks)" = $((n - 1)) ]' '[ "$(windows)" = "$w" ]'
converge "  ...and Herdr matches"
n=$(nblocks); w=$(windows)

# Close the workspace: hide the session, then unhide it.
H workspace.close "{\"workspace_id\":\"$(ws "$WS_LABEL")\"}" >/dev/null
hidden() { "$BIN" hidden --herdr-session "$HS" | grep -q "^$SID"; }
wait_for 10 hidden; check "workspace closed in Herdr hides the session" hidden
sleep 1
check "  ...the Rex session keeps running" all '[ "$(nblocks)" = "$n" ]' '[ "$(windows)" = "$w" ]'
check "  ...sync doesn't recreate it" [ -z "$(ws "$WS_LABEL")" ]
check "  ...verify ignores it" verify
"$BIN" unhide --herdr-session "$HS" "$SID" >/dev/null
wait_for 10 bash -c "[ -n \"\$(python3 -I tools/herdr-call.py $HS workspace.list | jq -r '.workspaces[]|select(.label==\"$WS_LABEL\").workspace_id')\" ]"
converge "unhide mirrors it again"

# A workspace made in Herdr becomes a Rex session; moving it moves the session.
new_root=$(mktemp -d /tmp/rh-m3-cwd.XXXXXX)
new_cwd=$new_root/$NEW_LABEL
mkdir "$new_cwd"
H workspace.create "{\"cwd\":\"$new_cwd\"}" >/dev/null
other() { rex api call session.list '{}' | jq -r ".sessions[]|select(.label==\"$NEW_LABEL\").session_id"; }
wait_for 10 bash -c "[ -n \"\$(rex api call session.list '{}' | jq -r '.sessions[]|select(.label==\"$NEW_LABEL\").session_id')\" ]"
OTHER=$(other)
check "new workspace in Herdr creates a Rex session named after its directory" [ -n "$OTHER" ]
if [ -n "$OTHER" ]; then
  if wait_for 15 "$BIN" verify --herdr-session "$HS" --only "$SID" --only "$OTHER" > /tmp/m3-verify.txt; then ok "  ...mirrored into that workspace"
  else bad "  ...mirrored into that workspace"; sed 's/^/      /' /tmp/m3-verify.txt; fi
  check "  ...one workspace with its label" [ "$(ws "$NEW_LABEL" | wc -l)" = 1 ]
  check "  ...Rex shell starts in the requested directory" [ "$(rex block call -s "$OTHER" process | jq -r '.foreground.cwd // .child.cwd')" = "$new_cwd" ]
  order() { rex api call session.list '{}' | jq -r "[.sessions[].session_id|select(.==\"$SID\" or .==\"$OTHER\")]|join(\" \")"; }
  first=$(order | cut -d' ' -f1)
  [ "$first" = "$SID" ] && mv=$(ws "$NEW_LABEL") || mv=$(ws "$WS_LABEL")
  H workspace.move "{\"workspace_id\":\"$mv\",\"insert_index\":0}" >/dev/null
  wait_for 10 bash -c "[ \"\$(rex api call session.list '{}' | jq -r '[.sessions[].session_id|select(.==\"$SID\" or .==\"$OTHER\")][0]')\" != $first ]"
  check "workspace moved in Herdr moves the Rex session" [ "$(order | cut -d' ' -f1)" != "$first" ]
fi

if [ -n "$OTHER" ]; then
  kill "$SYNC"
  wait "$SYNC" 2>/dev/null || true
  setsid "$BIN" sync --herdr-session "$HS" --only "$SID" --only "$OTHER" \
    --follow-cwd "$OTHER" >> "$log" 2>&1 < /dev/null & SYNC=$!
  other_label() { rex api call session.view "{\"session_id\":\"$OTHER\"}" | jq -r .label; }
  in_both() { [ "$(other_label)" = "$1" ] && [ -n "$(ws "$1")" ]; }
  rex send -s "$OTHER" "cd '$new_root'" >/dev/null
  rex send-key -s "$OTHER" Enter >/dev/null
  wait_for 12 in_both "${new_root##*/}"
  check "opted-in session follows cd in both Rex and Herdr" in_both "${new_root##*/}"
  rex send -s "$OTHER" "cd '$new_cwd'" >/dev/null
  rex send-key -s "$OTHER" Enter >/dev/null
  wait_for 12 in_both "$NEW_LABEL"
  check "opted-in session follows cd back" in_both "$NEW_LABEL"
  check "other sessions keep their labels" [ "$(view | jq -r .label)" = "$WS_LABEL" ]
fi
rmdir "$new_cwd" "$new_root"

# A reconcile can meet the Herdr server shutting down (the restart above).
stopping='Herdr [a-z_.]+( failed)?: .*(server_unavailable|Connection reset by peer|Connection refused|No such file)'
if grep -v -E "$stopping" "$log" | grep -q -i -E 'error|failed|panicked'; then
  bad "sync log has errors:"; sed 's/^/      /' "$log"
else ok "sync log clean"; fi
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
