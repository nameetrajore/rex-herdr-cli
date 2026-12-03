#!/usr/bin/env bash
# End-to-end check of the Herdr keybindings that call Rex (issue 020,
# src/keys.rs): `rex-herdr-cli keys herdr-config` makes a config, and a
# throwaway Herdr session rh-keys and its client both use it
# ($HERDR_CONFIG_PATH), as they would a person's own config.toml. Keys are
# typed into the client on a pseudo-terminal. Checks Herdr's own actions in
# a plain pane, Rex calls in attach panes (with sync running and while it is
# stopped), and that the config made from your own Herdr config is valid.
#
# Uses its own Herdr session rh-keys and a Rex session rh-keys-<n>, deleted at
# the end, and a private $XDG_STATE_HOME for the client so it opens no saved
# machines. Doesn't touch rex-local or default, nor your Herdr config.
set -uo pipefail
cd "$(dirname "$0")/.."
REPO=$PWD BIN=$REPO/target/debug/rex-herdr-cli
NAME=rh-keys
pass=0 fail=0
ok()  { echo "PASS  $*"; pass=$((pass + 1)); }
bad() { echo "FAIL  $*"; fail=$((fail + 1)); }
check() { local name=$1; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }
wait_for() { # wait_for <seconds> <command...>
  local end=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.3; done
}
is() { local want=$1; shift; [ "$("$@")" = "$want" ]; }
CLEAN=(env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID)
R() { python3 -I tools/herdr-call.py $NAME "$@"; }

herdr session list | grep -q "^$NAME " && { echo "Herdr session $NAME exists; delete it first"; exit 2; }
TMP=$(mktemp -d /tmp/rh-keys.XXXX)
SID= SYNC= VIEWER=
cleanup() {
  [ -n "$SYNC" ] && kill "$SYNC" 2>/dev/null
  [ -n "$VIEWER" ] && kill -- -"$VIEWER" 2>/dev/null
  [ -n "$SID" ] && rex session kill "$SID" >/dev/null 2>&1
  "${CLEAN[@]}" herdr --session $NAME server stop >/dev/null 2>&1
  wait_for 5 bash -c "! herdr session list | grep -q '^$NAME .*running'"
  herdr session delete $NAME >/dev/null 2>&1
  rm -rf "$TMP"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

# --- config -----------------------------------------------------------------
# The tmux-like keys of a typical config, with two keys for close_pane
# (only the first is typed below: a raw ESC ESC isn't read as alt+esc).
cat > "$TMP/base.toml" <<'EOF'
onboarding = false
[keys]
prefix = "ctrl+b"
split_vertical = "prefix+|"
split_horizontal = "prefix+minus"
close_pane = ["prefix+x", "alt+esc"]
new_tab = "prefix+c"
close_tab = "prefix+&"
[ui]
prompt_new_tab_name = false
confirm_close = false
EOF
"$BIN" keys herdr-config --base "$TMP/base.toml" --bin "$BIN" > "$TMP/herdr.toml"
check "keys herdr-config gives a valid Herdr config" env HERDR_CONFIG_PATH="$TMP/herdr.toml" herdr config check
check "  ...binding the five actions to commands" is 6 grep -c "^command = .*rex-herdr-cli' \(pane\|tab\) " "$TMP/herdr.toml"
"$BIN" keys herdr-config > "$TMP/own.toml"
check "  ...also from your own Herdr config"     env HERDR_CONFIG_PATH="$TMP/own.toml" herdr config check

# --- Herdr session and client ------------------------------------------------
(cd /tmp && setsid "${CLEAN[@]}" HERDR_CONFIG_PATH="$TMP/herdr.toml" herdr --session $NAME server </dev/null >/dev/null 2>&1 &)
wait_for 10 test -S "$HOME/.config/herdr/sessions/$NAME/herdr.sock" || { echo "Herdr server didn't start"; exit 2; }
mkdir -p "$TMP/state/herdr/client"
echo '{"version":1,"ssh":[]}' > "$TMP/state/herdr/client/endpoints.json"
mkfifo "$TMP/in"
setsid "${CLEAN[@]}" HERDR_CONFIG_PATH="$TMP/herdr.toml" XDG_STATE_HOME="$TMP/state" \
  bash -c 'exec 3<>"$1"; exec script -q -f -c "$2" /dev/null <&3 >"$3" 2>&1' _ \
  "$TMP/in" "stty cols 160 rows 48; exec herdr --session $NAME" "$TMP/screen.log" </dev/null >/dev/null 2>&1 &
VIEWER=$!
sleep 2
key() { printf '%b' "$1" > "$TMP/in"; sleep 0.25; }
press() { key '\x02'; key "$1"; } # prefix (ctrl+b), then a key
npanes() { R pane.list '{}' | jq '.panes | length'; }
ntabs() { R tab.list '{}' | jq '.tabs | length'; }
focused_pane() { R pane.list '{}' | jq -r '.panes[] | select(.focused) | .pane_id'; }

# --- Herdr's own actions in a plain pane ---------------------------------------
wait_for 10 is 1 npanes
press '|'
check "split in a plain pane is Herdr's own"    wait_for 5 is 2 npanes
press 'x'
check "  ...close too"                            wait_for 5 is 1 npanes
press 'c'
check "  ...new tab too"                          wait_for 5 is 2 ntabs
press '&'
check "  ...close tab too"                        wait_for 5 is 1 ntabs

# --- Rex calls in attach panes ------------------------------------------------
LABEL=rh-keys-$RANDOM
SID=$(rex new "$LABEL" --window one --shell none --json -- bash --norc --noprofile -i | jq -r .session_id)
A=$(rex api call session.list_blocks "{\"session_id\":\"$SID\"}" | jq -r '.blocks[0].block_id')
log=$TMP/sync.log
start_sync() {
  setsid "${CLEAN[@]}" "$BIN" sync --herdr-session $NAME --only "$SID" >> "$log" 2>&1 < /dev/null &
  SYNC=$!
}
stop_sync() { kill "$SYNC"; wait "$SYNC" 2>/dev/null; SYNC=; }
verify() { "$BIN" verify --herdr-session $NAME --only "$SID" > "$TMP/verify.txt" 2>&1; }
converge() { if wait_for 20 verify; then ok "$1"; else bad "$1"; sed 's/^/      /' "$TMP/verify.txt"; fi; }
view() { rex api call session.view "{\"session_id\":\"$SID\"}"; }
nblocks() { view | jq '[.windows[].layers[] | select(.kind=="tiled") | .blocks[]] | length'; }
nwindows() { view | jq '.windows | length'; }
blocks() { view | jq -r '.windows[].layers[] | select(.kind=="tiled") | .blocks[].block_id'; }
# The Herdr pane showing a Rex block.
pane_of() {
  local t; for t in $(R tab.list '{}' | jq -r '.tabs[].tab_id'); do
    R layout.export "{\"tab_id\":\"$t\"}" | jq -r --arg b "$1" '.. | objects | select(.type=="pane" and ((.command // [])|last) == $b) | .pane_id'
  done
}
focus_block() { R pane.focus "{\"pane_id\":\"$(pane_of "$1")\"}" >/dev/null; sleep 0.3; }
# Rex window 0's tiled layout, e.g. "(h A B)" with A for block $A, ? for others.
shape() {
  view | jq -r --arg a "$A" '
    def r: if .block_id then (if .block_id == $a then "A" else "?" end)
           else "(\(.split.direction[0:1]) \(.split.before|r) \(.split.after|r))" end;
    .windows[0].layers[] | select(.kind=="tiled") | .layout | r'
}

start_sync
converge "sync mirrors $LABEL"
focus_block "$A"
press '|'
check "prefix+| in an attach pane splits its Rex block right" wait_for 10 is "(h A ?)" shape
converge "  ...and Herdr shows it"
B=$(blocks | grep -vx "$A")
check "  ...with the new pane focused"           wait_for 8 is "$(pane_of "$B")" focused_pane
press '-'
check "prefix+minus splits the new block down"   wait_for 10 is "(h A (v ? ?))" shape
converge "  ...and Herdr shows it"
C=$(blocks | grep -vx "$A" | grep -vx "$B")
check "  ...with the new pane focused"           wait_for 8 is "$(pane_of "$C")" focused_pane
press 'x'
check "prefix+x closes the focused Rex block"    wait_for 10 is "(h A ?)" shape
check "  ...that one"                            bash -c "! rex api call session.view '{\"session_id\":\"$SID\"}' | grep -q '$C'"
converge "  ...and Herdr follows"
focus_block "$B"
press 'x'
check "  ...and another one"                     wait_for 10 is "A" shape
converge "  ...and Herdr follows"
focus_block "$A"
press 'c'
check "prefix+c makes a Rex window"              wait_for 10 is 2 nwindows
converge "  ...and Herdr shows it"
focused_tab() { R tab.list '{}' | jq -r '.tabs[] | select(.focused) | .tab_id'; }
W2=$(view | jq -r '.windows[1].window_id')
tab_of_last_block() { R pane.list '{}' | jq -r --arg p "$(pane_of "$(view | jq -r '.windows[1].layers[0].blocks[0].block_id')")" '.panes[] | select(.pane_id==$p) | .tab_id'; }
new_tab_focused() { [ "$(focused_tab)" = "$(tab_of_last_block)" ]; }
check "  ...and focuses its tab"                 wait_for 8 new_tab_focused
press '&'
check "prefix+& closes that Rex window"          wait_for 10 is 1 nwindows
check "  ...that one"                            bash -c "! rex api call session.view '{\"session_id\":\"$SID\"}' | grep -q '$W2'"
converge "  ...and Herdr follows"

# --- while sync is stopped -----------------------------------------------------
# The point of calling Rex directly: an action isn't lost while sync restarts.
stop_sync
focus_block "$A"
press '|'
check "with sync stopped, prefix+| still splits in Rex" wait_for 10 is "(h A ?)" shape
start_sync
converge "  ...and sync shows it once it runs again"

echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
