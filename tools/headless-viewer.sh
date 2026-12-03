#!/usr/bin/env bash
# Keep a Herdr client attached to a session on a pseudo-terminal of a chosen
# size, so panes in that session get real sizes without a person viewing it.
# Herdr only sizes panes of a session that a client is viewing (issue 003).
#
#   tools/headless-viewer.sh start [session] [cols] [rows]
#   tools/headless-viewer.sh resize <cols> <rows>
#   tools/headless-viewer.sh stop
#
# VIEWER=<name> runs a separate instance, so a check can keep its own viewer
# while another one runs.
#
# HOST_BG=rgb:RRRR/GGGG/BBBB answers Herdr's question for the host terminal's
# background, so panes answer OSC 11 with it. Herdr has no answer otherwise
# (no real terminal here). The server then uses it for every pane: use it
# only on a throwaway Herdr session, never on one a person views.
set -euo pipefail
dir=${XDG_RUNTIME_DIR:-/tmp}/rex-herdr-cli-viewer${VIEWER:+-$VIEWER}
mkdir -p "$dir"

case ${1:-} in
start)
  session=${2:-rex-local} cols=${3:-120} rows=${4:-40}
  [ -f "$dir/pid" ] && kill -0 "$(cat "$dir/pid")" 2>/dev/null && { echo "already running"; exit 1; }
  rm -f "$dir/in" && mkfifo "$dir/in"
  # Not nested: this terminal isn't shown inside Herdr, so drop the pane's
  # Herdr variables that trigger Herdr's nesting guard.
  # Every descriptor is redirected so nothing keeps the caller's output
  # open; the FIFO, opened read-write, gives `script` a stdin that never ends.
  setsid env -u HERDR_ENV -u HERDR_PANE_ID -u HERDR_SOCKET_PATH -u HERDR_TAB_ID -u HERDR_WORKSPACE_ID \
    bash -c 'exec 3<>"$1"; exec script -q -f -c "$2" /dev/null <&3 >"$3" 2>&1' _ \
    "$dir/in" "stty cols $cols rows $rows; tty > '$dir/tty'; exec herdr --session '$session'" "$dir/screen.log" \
    </dev/null >/dev/null 2>&1 &
  echo $! > "$dir/pid"
  sleep 2
  [ -n "${HOST_BG:-}" ] && printf '\033]11;%s\033\\' "$HOST_BG" > "$dir/in"
  echo "viewer on $(cat "$dir/tty" 2>/dev/null) for session $session at ${cols}x${rows}"
  ;;
resize)
  stty -F "$(cat "$dir/tty")" cols "$2" rows "$3"
  ;;
stop)
  [ -f "$dir/pid" ] && kill -- -"$(cat "$dir/pid")" 2>/dev/null || true
  rm -f "$dir/pid" "$dir/tty" "$dir/in"
  ;;
*) sed -n 2,16p "$0"; exit 2 ;;
esac
