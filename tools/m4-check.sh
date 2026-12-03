#!/usr/bin/env bash
# End-to-end M4 checks: `attach` and `sync` against remote Rex servers over
# Tailscale (wss://), including reconnects (issue 013).
#
#   tools/m4-check.sh                # every server in REX_HERDR_TEST_SERVERS
#   tools/m4-check.sh local mbp      # local, a name from that list, or an address
#
# REX_HERDR_TEST_SERVERS="mbp=studio.tail1234.ts.net dev=devbox.tail1234.ts.net"
# names the remote Rex servers (addresses as `-S` takes them, including
# unix:// for a second local server, as tools/contained-test.sh uses); set it in the
# environment or in tools/local.env (not in git). Use test machines, or only
# throwaway sessions: the check creates and kills its own `rh-m4-*` session.
#
# For each server: a throwaway Rex session rh-m4-<n> on that server and a
# throwaway Herdr session rh-m4-<server>, both deleted at the end. Doesn't
# touch rex-local or default. Reconnects are forced with
# REX_HERDR_TEST_DROP_EVERY (src/rex.rs), which drops every Rex connection
# that long after it opens, without a close frame, and
# REX_HERDR_TEST_DROP_FRESH=1, which reconnects as a new client.
# REX_HERDR_TEST_STALL_HANDSHAKE=<n> makes the n-th handshake go silent
# after the WebSocket upgrade, as a link that dies just then: it must time
# out and be retried, not hang.
set -uo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD BIN=$REPO/target/debug/rex-herdr-cli
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
check() { local name=$1; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }
wait_for() { # wait_for <seconds> <command...>
  local end=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done
}
is() { local want=$1; shift; [ "$("$@")" = "$want" ]; }
# Herdr and rex-herdr-cli as if not inside Herdr: this script may run in a pane.
clean() { env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID "$@"; }
R() { python3 -I tools/herdr-call.py "$HS" "$@"; }
H() { clean herdr --session "$HS" "$@"; }
X() { rex $RS "$@"; }        # the rex CLI on the server under test
B() { clean "$BIN" $RS "$@"; } # rex-herdr-cli on it
pread() { H pane read "$P" --source visible 2>/dev/null; }
shows() { pread | grep -q "$1"; }
type_line() { H pane send-text "$P" "$1" >/dev/null; H pane send-keys "$P" enter >/dev/null; }
export -f clean R H X B pread shows

[ ! -f tools/local.env ] || . tools/local.env
SERVERS=${REX_HERDR_TEST_SERVERS:-}

address() { # address <name>: from REX_HERDR_TEST_SERVERS, else the name itself
  [ "$1" = local ] && return
  local s
  for s in $SERVERS; do [ "${s%%=*}" = "$1" ] && { echo "${s#*=}"; return; }; done
  echo "$1"
}

run_server() { # run_server <name>
  ADDR=$(address "$1")
  HS=rh-m4-${1//[^a-z0-9-]/-}
  RS=${ADDR:+-S $ADDR}
  export HS RS BIN
  echo "=== $1 (${ADDR:-local}), Herdr session $HS"

  herdr session list | grep -q "^$HS " && { bad "Herdr session $HS exists; delete it first"; return; }
  (cd /tmp && setsid env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH herdr --session "$HS" server </dev/null >/dev/null 2>&1 &)
  wait_for 10 test -S "$HOME/.config/herdr/sessions/$HS/herdr.sock" || { bad "Herdr server $HS didn't start"; return; }
  VIEWER=$HS tools/headless-viewer.sh start "$HS" 160 48 >/dev/null
  LABEL=rh-m4-$RANDOM
  SID=$(X new "$LABEL" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
  BID=$(X api call session.list_blocks "{\"session_id\":\"$SID\"}" | jq -r '.blocks[0].block_id')
  SYNC= log=$(mktemp /tmp/m4-sync.XXXX.log) EXTRA=
  cleanup_server() {
    [ -n "$SYNC" ] && kill "$SYNC" 2>/dev/null
    pgrep -x rex-herdr-cli -a | awk -v s=" attach $SID " 'index($0, s) {print $1}' | xargs -r kill -TERM
    X session kill "$SID" >/dev/null 2>&1
    for s in $EXTRA; do X session kill "$s" >/dev/null 2>&1; done
    VIEWER=$HS tools/headless-viewer.sh stop
    H session stop "$HS" >/dev/null 2>&1 || herdr session stop "$HS" >/dev/null 2>&1
    wait_for 5 bash -c "! herdr session list | grep -q '^$HS .*running'"
    herdr session delete "$HS" >/dev/null 2>&1
  }
  trap cleanup_server EXIT
  trap 'exit 130' INT TERM HUP
  echo "Rex session $LABEL (${SID: -6}), block ${BID: -6}; sync log $log"
  rsize() { X api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$BID\"}"; }

  # --- ls ---------------------------------------------------------------------
  out=$(B ls)
  check "ls lists the session" grep -q "^$LABEL " <<<"$out"

  # --- attach -----------------------------------------------------------------
  wait_for 10 bash -c "[ -n \"\$(R pane.list '{}' | jq -r '.panes[0].pane_id // empty')\" ]"
  P=$(R pane.list '{}' | jq -r '.panes[0].pane_id'); export P
  prect() { H pane layout --pane "$P" | jq -c ".result.layout.panes[]|select(.pane_id==\"$P\").rect"; }
  same_size() {
    local r p; r=$(rsize) p=$(prect)
    [ "$(jq .columns <<<"$r")" = "$(jq .width <<<"$p")" ] && [ "$(jq .rows <<<"$r")" = "$(jq .height <<<"$p")" ]
  }
  owned() { rsize | jq -e '.owner != null' >/dev/null; }
  attach_running() { pgrep -x rex-herdr-cli -a | grep -q " attach $SID "; }
  stop_attach() {
    pgrep -x rex-herdr-cli -a | awk -v s=" attach $SID " 'index($0, s) {print $1}' | xargs -r kill -TERM
    wait_for 5 shows ATTACH-EXIT=0
  }
  attach() { # attach [env...]: start attach in the pane
    H pane run "$P" "clear; env $* $BIN $RS attach $SID $BID; echo ATTACH-EXIT=\$status" >/dev/null
  }
  sleep 1
  attach
  check "attach takes ownership (--own start)"     wait_for 10 owned
  check "Rex size = pane size $(prect | jq -r '"\(.width)x\(.height)"')" wait_for 8 same_size
  type_line "echo typed-\$((6*7))"
  check "typing reaches Rex, its echo the pane"    wait_for 8 shows '^typed-42'
  VIEWER=$HS tools/headless-viewer.sh resize 110 34
  sleep 1.5
  check "pane resize follows to Rex $(prect | jq -r '"\(.width)x\(.height)"')" wait_for 8 same_size
  VIEWER=$HS tools/headless-viewer.sh resize 160 48; sleep 1.5
  check "attach exits 0 on SIGTERM"                stop_attach

  # --- attach reconnects ------------------------------------------------------
  attach REX_HERDR_TEST_DROP_EVERY=3
  wait_for 10 owned
  type_line "clear; for i in \$(seq 1 30); do echo line-\$i; sleep 0.3; done; echo lines-done"
  sleep 12   # 3-4 drops of each connection while output flows
  check "attach survives dropped connections"      attach_running
  lines_whole() {
    local t; t=$(pread)
    grep -q '^lines-done' <<<"$t" && [ "$(grep '^line-' <<<"$t" | tr '\n' ' ')" = "$(seq -f 'line-%g' 1 30 | tr '\n' ' ')" ]
  }
  check "output across drops arrives whole, in order" wait_for 10 lines_whole
  # Keys sent while a connection drops are lost, as on any dead link
  # (Rex may or may not have taken them): type again, up to 3 times.
  type_works() { # type_works <word>
    local i; for i in 1 2 3; do
      type_line "echo $1-\$((6*7))"
      wait_for 8 shows "^$1-42" && return 0
    done; return 1
  }
  check "typing works after reconnects"            type_works after-drops
  check "  ...and the block is owned again"      wait_for 6 owned
  stop_attach
  # Reconnecting as a new client (Rex kept the old one less than 60 s, or
  # restarted): attach attaches again.
  attach REX_HERDR_TEST_DROP_EVERY=3 REX_HERDR_TEST_DROP_FRESH=1
  sleep 8
  check "typing works after reconnects as a new client" type_works fresh
  check "  ...and attach still runs"               attach_running
  stop_attach
  # Handshake 3 (the first reconnect, control or data) goes silent after
  # the upgrade; it times out after 15 s and the next attempt works.
  attach REX_HERDR_TEST_DROP_EVERY=4 REX_HERDR_TEST_STALL_HANDSHAKE=3
  sleep 26
  check "attach gets past a handshake that stalls" type_works unstalled
  check "  ...and attach still runs"               attach_running
  stop_attach

  # --- sync -------------------------------------------------------------------
  verify() { B verify --herdr-session "$HS" --only "$SID" > /tmp/m4-verify.txt 2>&1; }
  converge() { if wait_for 20 verify; then ok "$1"; else bad "$1"; sed 's/^/      /' /tmp/m4-verify.txt; fi; }
  start_sync() { # start_sync [env...]: start sync and wait until it mirrors
    local n; n=$(grep -c '^rex-herdr-cli sync: mirroring' "$log")
    setsid env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH REX_HERDR_ONLY="$SID" "$@" "$BIN" $RS sync --herdr-session "$HS" >> "$log" 2>&1 < /dev/null &
    SYNC=$!
    wait_for 20 bash -c "[ \$(grep -c '^rex-herdr-cli sync: mirroring' $log) -gt $n ]"
  }
  stop_sync() { kill "$SYNC"; wait "$SYNC" 2>/dev/null; SYNC=; }
  blocks() { X api call session.view "{\"session_id\":\"$SID\"}" | jq -r '.windows[].layers[]|select(.kind=="tiled").blocks[].block_id'; }
  nblocks() { blocks | wc -l; }
  other_block() { blocks | grep -v "$BID" | head -1; }
  tabs() { R tab.list "{\"workspace_id\":\"$(R workspace.list | jq -r --arg l "$LABEL" '.workspaces[]|select(.label==$l).workspace_id')\"}" | jq -r '.tabs[].tab_id'; }
  pane_node() { # the Herdr layout node showing a Rex block
    local t; for t in $(tabs); do
      R layout.export "{\"tab_id\":\"$t\"}" | jq -c --arg b "$1" '.. | objects | select(.type=="pane" and ((.command // [])|last) == $b)'
    done
  }
  pane_of() { pane_node "$1" | jq -r .pane_id; }
  start_sync REX_HERDR_TEST_DROP_EVERY=
  converge "sync mirrors the session"
  if [ -n "$ADDR" ]; then
    node=$(pane_node "$BID")
    case $ADDR in unix://* | wss://*) want=$ADDR ;; *) want=wss://$ADDR ;; esac
    check "  ...its attach panes carry -S $want" grep -qF "\"-S\",\"$want\"" <<<"$node"
  fi
  X split -s "$SID" -b "$BID" --split right --shell none -- bash --norc --noprofile -i >/dev/null
  wait_for 10 is 2 nblocks
  converge "split in Rex followed"
  zoom() { X api call session.zoom_block "{\"session_id\":\"$SID\",\"block_id\":\"$BID\",\"zoom\":$1}" >/dev/null; }
  herdr_zoomed() { local t; for t in $(tabs); do R layout.export "{\"tab_id\":\"$t\"}" | jq -r .layout.zoomed; done; }
  zoom true
  check "zoom in Rex zooms the Herdr pane"         wait_for 10 is true herdr_zoomed
  zoom false
  check "unzoom in Rex unzooms it"                 wait_for 10 is false herdr_zoomed
  X api call block.close "{\"session_id\":\"$SID\",\"block_id\":\"$(other_block)\"}" >/dev/null
  wait_for 10 is 1 nblocks
  converge "close in Rex followed"
  R pane.split "{\"target_pane_id\":\"$(pane_of "$BID")\",\"direction\":\"right\"}" >/dev/null
  check "split in Herdr makes a Rex block"         wait_for 15 is 2 nblocks
  converge "  ...and Herdr matches"
  sleep 2
  R pane.close "{\"pane_id\":\"$(pane_of "$(other_block)")\"}" >/dev/null
  check "pane closed in Herdr closes the Rex block" wait_for 15 is 1 nblocks
  converge "  ...and Herdr matches"

  # --- sync reconnects --------------------------------------------------------
  stop_sync
  start_sync REX_HERDR_TEST_DROP_EVERY=4
  converge "sync restarted (connections drop every 4 s)"
  pane=$(pane_of "$BID")
  check "sync reconnects"                          wait_for 15 bash -c "[ \$(grep -c 'reconnected to Rex' $log) -ge 2 ]"
  check "  ...keeping Herdr's panes"               is "$pane" pane_of "$BID"
  X split -s "$SID" -b "$BID" --split below --shell none -- bash --norc --noprofile -i >/dev/null
  wait_for 10 is 2 nblocks
  converge "split in Rex followed across reconnects"
  check "sync is still running"                    kill -0 "$SYNC"
  stop_sync
  start_sync REX_HERDR_TEST_DROP_EVERY=4 REX_HERDR_TEST_DROP_FRESH=1
  check "sync reconnects as a new client"          wait_for 15 bash -c "grep -q 'client resumed: false' $log"
  sleep 2
  X api call block.close "{\"session_id\":\"$SID\",\"block_id\":\"$(other_block)\"}" >/dev/null
  wait_for 10 is 1 nblocks
  converge "close in Rex followed after reconnecting as a new client"
  stop_sync

  # A reconnect whose handshake stalls after the upgrade times out and is
  # retried instead of leaving sync disconnected for good.
  count() { grep -c "$1" "$log"; }
  nl=$(count 'lost the connection') n=$(count 'reconnected to Rex')
  start_sync REX_HERDR_TEST_DROP_EVERY=4 REX_HERDR_TEST_STALL_HANDSHAKE=2
  wait_for 15 bash -c "[ \$(grep -c 'lost the connection' $log) -gt $nl ]"; lost_at=$SECONDS
  check "sync gets past a reconnect that stalls"   wait_for 30 bash -c "[ \$(grep -c 'reconnected to Rex' $log) -gt $n ]"
  check "  ...after the handshake timed out (>= 10 s)" test $((SECONDS - lost_at)) -ge 10
  X split -s "$SID" -b "$BID" --split right --shell none -- bash --norc --noprofile -i >/dev/null
  wait_for 10 is 2 nblocks
  converge "split in Rex followed after a stalled reconnect"
  stop_sync

  # --only with a glob: sessions are matched by label as they appear, and
  # dropped when renamed out of it. All are rh-* sessions made here.
  ws_labels() { R workspace.list | jq -r '.workspaces[].label'; }
  has_ws() { ws_labels | grep -qxF "$1"; }
  start_sync REX_HERDR_ONLY="$LABEL*"
  converge "sync --only '$LABEL*' mirrors the session"
  B2=$LABEL-b OTHER=rh-m4-other-$RANDOM
  S2=$(X new "$B2" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
  S3=$(X new "$OTHER" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
  EXTRA="$S2 $S3"
  check "  ...a new session matching it appears"   wait_for 15 has_ws "$B2"
  sleep 3
  check "  ...a new session not matching it doesn't" bash -c "$(declare -f ws_labels has_ws); ! has_ws '$OTHER'"
  RENAMED=rh-m4-renamed-$RANDOM
  X api call session.set_label "{\"session_id\":\"$S2\",\"label\":\"$RENAMED\"}" >/dev/null
  check "  ...a session renamed out of it goes"    wait_for 45 bash -c "$(declare -f ws_labels has_ws); ! has_ws '$B2' && ! has_ws '$RENAMED'"
  check "  ...and the first one stays"             has_ws "$LABEL"
  stop_sync

  cleanup_server
  trap - EXIT
}

names=("$@")
if [ ${#names[@]} -eq 0 ]; then
  for s in $SERVERS; do names+=("${s%%=*}"); done
  [ ${#names[@]} -gt 0 ] || { echo "no servers: give them as arguments or set REX_HERDR_TEST_SERVERS (see the top of $0)"; exit 2; }
fi
for name in "${names[@]}"; do run_server "$name"; done
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
