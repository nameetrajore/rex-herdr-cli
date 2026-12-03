#!/usr/bin/env bash
# Report each line typed as a program status (OSC 7501), for checking that
# `attach` shows any program's status in Herdr (tools/agent-check.sh).
#
#   tools/status-reporter.sh [app]
#   then type: <state> [message]   e.g. "working building", "blocked", "clear"
app=${1:-status-reporter}
while read -r state msg; do
  printf '\e]7501;state=%s:app=%s:msg=%s\e\\' "$state" "$app" "$(printf %s "$msg" | base64 -w0)"
  echo "reported $state"
done
