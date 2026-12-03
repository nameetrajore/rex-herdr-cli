#!/usr/bin/env bash
# End-to-end M1 checks for `rex-herdr-cli attach`, run where Rex terminals live:
# a pane in the `rex-local` Herdr machine (docs/SPEC.md §5, issue 018).
#
# Creates a throwaway Rex session `m1-check-<n>` running bash, attaches to
# its block from a new `m1-check` tab, drives it through Herdr and compares
# with what Rex reports, then kills the session (also when interrupted).
# Saves and restores the clipboard (text only).
#
#   tools/m1-check.sh            # all checks
#   SKIP_PI=1 tools/m1-check.sh  # skip the pi agent check (slow)
set -uo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD BIN=$REPO/target/debug/rex-herdr-cli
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
H() { herdr $HT "$@"; }
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
check() { local name=$1; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }
wait_for() { # wait_for <seconds> <command...>
  local end=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done
}

# One sync per Herdr session (src/sync.rs `lock`): fail fast if one runs.
LOCK=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr/sync-$HS.lock
if [ -e "$LOCK" ] && ! flock -n "$LOCK" true; then
  echo "a rex-herdr-cli sync owns Herdr session $HS ($LOCK is locked; rex-herdr-cli-sync@$HS.service?); stop it first"; exit 2
fi
# --- setup ------------------------------------------------------------------
SID=$(rex new "m1-check-$RANDOM" --window test --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
trap 'rex session kill "$SID" >/dev/null 2>&1' EXIT
trap 'exit 130' INT TERM HUP
BID=$("$BIN" ls --json | jq -r ".[]|select(.session.session_id==\"$SID\").blocks[0].block_id")
cap() { rex capture -s "$SID" --block "$BID" 2>/dev/null; }
rsize() { rex api call com.superlogical.terminal.size "{\"session_id\":\"$SID\",\"block_id\":\"$BID\"}"; }
viewer_started=
if ! [ -f "${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer/pid" ]; then
  tools/headless-viewer.sh start "$HS" 160 48 >/dev/null; viewer_started=1
fi
P=$(H tab create --label m1-check --cwd "$REPO" --no-focus | jq -r '.result.root_pane.pane_id')
prect() { H pane layout --pane "$P" | jq -c ".result.layout.panes[]|select(.pane_id==\"$P\").rect"; }
pread() { H pane read "$P" --source visible 2>/dev/null; }
type_line() { H pane send-text "$P" "$1" >/dev/null; H pane send-keys "$P" enter >/dev/null; }
agent() { H agent list | jq -r ".result.agents[]|select(.pane_id==\"$P\").agent_status"; }
export P SID BID HT; export -f H pread agent
cleanup() {
  H tab close "$(H pane get "$P" 2>/dev/null | jq -r '.result.pane.tab_id')" >/dev/null 2>&1
  rex session kill "$SID" >/dev/null 2>&1
  [ -n "$viewer_started" ] && tools/headless-viewer.sh stop
  # wl-copy leaves a process serving the clipboard; keep it off our output.
  [ -n "${clip:-}" ] && { wl-copy < "$clip" >/dev/null 2>&1; rm -f "$clip"; }
}
trap cleanup EXIT
echo "Rex block ${BID: -6} in session ${SID: -6}, Herdr pane $P on $HS"

# --- attach, size -------------------------------------------------------------
sleep 1.5
H pane run "$P" "$BIN attach $SID $BID; echo ATTACH-EXIT=\$status" >/dev/null
same_size() {
  local r p; r=$(rsize) p=$(prect)
  [ "$(jq .columns <<<"$r")" = "$(jq .width <<<"$p")" ] && [ "$(jq .rows <<<"$r")" = "$(jq .height <<<"$p")" ]
}
owned() { rsize | jq -e '.owner != null' >/dev/null; }
check "attach takes ownership"                   wait_for 8 owned
check "Rex size = pane size $(prect | jq -r '"\(.width)x\(.height)"')" wait_for 5 same_size

# --- typing ---------------------------------------------------------------------
type_line "echo typed-\$((6*7))"
check "typing reaches Rex, output reaches the pane" wait_for 5 bash -c "pread | grep -q '^typed-42'"

# --- resize -----------------------------------------------------------------
tools/headless-viewer.sh resize 110 34
check "pane resize follows to Rex $(sleep 1.5; prect | jq -r '"\(.width)x\(.height)"')" wait_for 5 same_size
tools/headless-viewer.sh resize 160 48; sleep 1.5

# --- colours: Rex answers colour queries with the pane's theme --------------
# Herdr knows the background only from a client's real terminal, so this
# runs in a throwaway Herdr session whose viewer reports a known one
# (tools/headless-viewer.sh HOST_BG), with its own Rex session.
theme_check() {
  local name=rh-m1-theme bg=rgb:1212/3434/5656 tsid tbid tp
  local C=(env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID)
  herdr session list | grep -q "^$name " && { echo "Herdr session $name exists; delete it first" >&2; return 1; }
  (cd /tmp && setsid "${C[@]}" herdr --session $name server </dev/null >/dev/null 2>&1 &)
  wait_for 10 test -S "$HOME/.config/herdr/sessions/$name/herdr.sock" || return 1
  HOST_BG=$bg VIEWER=$name tools/headless-viewer.sh start $name 120 40 >/dev/null
  tsid=$(rex new "$name-$RANDOM" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
  tbid=$(rex api call session.list_blocks "{\"session_id\":\"$tsid\"}" | jq -r '.blocks[0].block_id')
  tp=$(python3 tools/herdr-call.py $name pane.list '{}' | jq -r '.panes[0].pane_id')
  "${C[@]}" herdr --session $name pane run "$tp" "$BIN attach $tsid $tbid" >/dev/null
  wait_for 8 bash -c "rex api call com.superlogical.terminal.size '{\"session_id\":\"$tsid\",\"block_id\":\"$tbid\"}' | jq -e '.owner != null' >/dev/null"
  rex send -s "$tsid" "python3 $REPO/tools/term-probe.py"$'\n' >/dev/null
  wait_for 6 bash -c "rex capture -s $tsid --block $tbid | grep -q PROBE-DONE"
  local ok=1
  rex capture -s "$tsid" --block "$tbid" | grep 'OSC 11' | grep -qF "$bg" && ok=0
  rex session kill "$tsid" >/dev/null 2>&1
  VIEWER=$name tools/headless-viewer.sh stop
  "${C[@]}" herdr --session $name session stop $name >/dev/null 2>&1
  wait_for 5 bash -c "! herdr session list | grep -q '^$name .*running'"
  herdr session delete $name >/dev/null 2>&1
  return $ok
}
check "Rex answers OSC 11 with the pane's background" theme_check

# --- keys and paste through the whole chain ---------------------------------
type_line "python3 $REPO/tools/key-echo.py 20"
wait_for 5 bash -c "rex capture -s $SID --block $BID | grep -q KEY-ECHO-READY"
H pane send-keys "$P" ctrl+shift+a >/dev/null; sleep 0.3
H pane send-keys "$P" alt+enter >/dev/null; sleep 0.3
H pane send-text "$P" "héllo ✓" >/dev/null; sleep 0.3
H pane run "$P" "pasted-line" >/dev/null; sleep 0.3
H pane send-keys "$P" q >/dev/null
wait_for 5 bash -c "rex capture -s $SID --block $BID | grep -q KEY-ECHO-DONE"
keys=$(cap)
check "Kitty key ctrl+shift+a → ESC[97;6u" grep -qF "IN '\x1b[97;6u'" <<<"$keys"
check "alt+enter → ESC[13;3u"              grep -qF "IN '\x1b[13;3u'" <<<"$keys"
check "Unicode text"                        grep -qF "IN 'héllo ✓'" <<<"$keys"
check "bracketed paste"                     grep -qF "IN '\x1b[200~pasted-line\x1b[201~" <<<"$keys"

# --- clipboard --------------------------------------------------------------
# With a Wayland desktop attach copies with wl-copy; without one (as in
# tools/contained-test.sh) it sends OSC 52 to its pane, and Herdr passes
# it to the viewing client, here the headless viewer.
has_wayland() { [ -n "${WAYLAND_DISPLAY:-}" ] || compgen -G "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/wayland-*" >/dev/null; }
if ! has_wayland; then
  tok="m1-clip-$RANDOM"
  b64=$(printf %s "$tok" | base64 -w0)
  type_line "printf '\\e]52;c;%s\\a' \$(printf %s $tok | base64 -w0); echo copied"
  check "OSC 52 inside Rex → OSC 52 to the Herdr client (no Wayland)" \
    wait_for 5 grep -qaF $'\e]52;c;'"$b64" "${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer/screen.log"
elif wl-paste --list-types 2>/dev/null | grep -q '^image/'; then
  echo "SKIP  clipboard (an image is on the clipboard)"
else
  clip=$(mktemp); wl-paste --no-newline > "$clip" 2>/dev/null
  tok="m1-clip-$RANDOM"
  type_line "printf '\\e]52;c;%s\\a' \$(printf %s $tok | base64 -w0); echo copied"
  check "OSC 52 inside Rex → laptop clipboard" wait_for 5 bash -c "[ \"\$(wl-paste --no-newline)\" = $tok ]"
fi

# --- nvim repaint on re-attach ----------------------------------------------
type_line "clear; nvim -u NONE -c 'set number' $REPO/docs/SPEC.md"
wait_for 6 bash -c "rex capture -s $SID --block $BID | grep -q 'rex-herdr-cli'"
pgrep -a -x rex-herdr-cli | awk -v c="$BIN attach $SID $BID" 'substr($0, index($0, " ") + 1) == c {print $1}' | xargs -r kill -TERM
wait_for 5 bash -c "pread | grep -q ATTACH-EXIT=0" && ok "SIGTERM: attach exits 0" || bad "SIGTERM: attach exits 0"
H pane run "$P" "clear; $BIN attach $SID $BID; echo ATTACH-EXIT=\$status" >/dev/null
check "re-attach repaints nvim" wait_for 6 bash -c "pread | grep -q 'Spec (draft'"
type_line ":qa!"
at_prompt() { rex capture -s "$SID" --block "$BID" | grep -v '^\s*$' | tail -1 | grep -q '\$ *$'; }
export -f at_prompt
wait_for 5 bash -c at_prompt || bad "nvim quit"
sleep 1
check "no terminal query replies typed into Rex" bash -c '! rex capture -s "$SID" --block "$BID" | grep -q -E "62;22c|\\[\\?[0-9;]*c"'

# --- agent detection --------------------------------------------------------
if [ -z "${SKIP_PI:-}" ]; then
  type_line "cd /tmp && pi --no-session"
  if wait_for 20 bash -c '[ "$(agent)" = idle ]'; then
    ok "pi inside Rex shows as a Herdr agent on $HS"
    H pane send-text "$P" "/quit" >/dev/null; sleep 0.3; H pane send-keys "$P" enter >/dev/null
    check "quitting pi releases the agent" wait_for 10 bash -c '[ -z "$(agent)" ]'
  else
    bad "pi inside Rex shows as a Herdr agent on $HS"
  fi
fi

# --- block closed -----------------------------------------------------------
rex api call block.close "{\"session_id\":\"$SID\",\"block_id\":\"$BID\"}" >/dev/null
check "block closed → attach exits 0" wait_for 5 bash -c "pread | grep -q ATTACH-EXIT=0"

echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
