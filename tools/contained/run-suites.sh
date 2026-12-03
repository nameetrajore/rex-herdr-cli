#!/usr/bin/env bash
# Runs inside the container that tools/contained-test.sh starts: checks the
# container is isolated, starts two Rex servers and a Herdr server of its
# own, then runs the end-to-end suites one at a time.
#
#   run-suites.sh [suite...]   # m1 m2 own m3 agent keys m4 (default: all)
#
# The second Rex server, on another Unix socket, stands in for a remote
# server in m4 ("second"). Neither pi nor systemd is here: the scripts in
# tools/contained/stubs stand in for pi and `systemd-run`.
set -uo pipefail
cd /src
ALL=(m1 m2 own m3 agent keys m4)
suites=("$@"); [ ${#suites[@]} -gt 0 ] || suites=("${ALL[@]}")
for s in "${suites[@]}"; do
  [[ " ${ALL[*]} " == *" $s "* ]] || { echo "unknown suite $s (have: ${ALL[*]})"; exit 2; }
done

die() { echo "contained: $*" >&2; exit 2; }
[ -f /run/.containerenv ] || die "not in a container; run tools/contained-test.sh"
[ "$(id -u)" != 0 ] || die "running as root"

# --- isolation -------------------------------------------------------------
# Nothing from the host may be mounted but the Rex and Herdr binaries and
# Rex's terminfo entries (and what the container engine itself adds).
allowed=" /usr/local/bin/rex /usr/local/bin/herdr /usr/share/terminfo/r/rex /usr/share/terminfo/x/xterm-rex "
allowed+=" /etc/hosts /etc/hostname /etc/resolv.conf /run/.containerenv /run/notify /run/podman-init / "
while read -r point fstype; do
  case $fstype in proc | sysfs | cgroup | cgroup2 | devpts | mqueue | devtmpfs) continue ;; esac
  case $point in /proc/* | /sys/* | /dev | /dev/*) continue ;; esac
  [[ $allowed == *" $point "* ]] || die "unexpected mount $point ($fstype): refusing to run"
done < <(awk '{for (i = 7; $i != "-"; i++); print $5, $(i + 1)}' /proc/self/mountinfo)
[ "$(ls /sys/class/net 2>/dev/null | grep -vx lo)" = "" ] || die "the container has a network; run it with --network none"

export HOME=/home/tester SHELL=/usr/bin/fish
export XDG_RUNTIME_DIR=/tmp/rh-runtime XDG_CONFIG_HOME=$HOME/.config XDG_STATE_HOME=$HOME/.local/state \
  XDG_DATA_HOME=$HOME/.local/share XDG_CACHE_HOME=$HOME/.cache
unset REX_SERVER WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
for v in $(env | grep -o '^HERDR_[A-Z_]*'); do unset "$v"; done
REX2=/tmp/rh-rex2
export REX_HERDR_TEST_SESSION=rex-local REX_HERDR_TEST_SERVERS="second=unix://$REX2/server.sock"
export PATH=/src/tools/contained/stubs:$PATH
mkdir -p -m 700 "$XDG_RUNTIME_DIR" "$REX2" "$HOME/.config/herdr"
# No scrollbars: the checks compare a pane's rect with its terminal's size,
# which a scrollbar makes one column narrower (the author's config has none).
printf 'onboarding = false\n[ui]\npane_scrollbars = false\n' > "$HOME/.config/herdr/config.toml"

# --- servers ---------------------------------------------------------------
wait_for() { local end=$((SECONDS + $1)); shift; until "$@"; do [ $SECONDS -ge $end ] && return 1; sleep 0.2; done; }
rex server run --restore=false > /tmp/rex.log 2>&1 &
rex server run --restore=false --listen "unix://$REX2/server.sock" --state-dir "$REX2/state" > /tmp/rex2.log 2>&1 &
wait_for 10 test -S "$XDG_RUNTIME_DIR/rex/server.sock" || { cat /tmp/rex.log; die "Rex server didn't start"; }
wait_for 10 test -S "$REX2/server.sock" || { cat /tmp/rex2.log; die "second Rex server didn't start"; }
(cd /tmp && setsid herdr --session rex-local server </dev/null >/tmp/herdr.log 2>&1 &)
wait_for 10 test -S "$HOME/.config/herdr/sessions/rex-local/herdr.sock" || { cat /tmp/herdr.log; die "Herdr didn't start"; }
target/debug/rex-herdr-cli ls >/dev/null || die "rex-herdr-cli can't reach $XDG_RUNTIME_DIR/rex/server.sock"
echo "Rex: unix://$XDG_RUNTIME_DIR/rex/server.sock and unix://$REX2/server.sock; Herdr: $HOME/.config/herdr/sessions/rex-local"
echo "rex-herdr-cli ${REX_HERDR_REVISION:-?}, $(herdr --version)"

# --- suites ----------------------------------------------------------------
declare -A result
failed=0
for s in "${suites[@]}"; do
  case $s in
    m4) cmd=(tools/m4-check.sh local second) ;;
    *) cmd=("tools/$s-check.sh") ;;
  esac
  echo; echo "=== $s: ${cmd[*]}"
  log=/tmp/suite-$s.log
  touch /tmp/suite-start
  "${cmd[@]}" 2>&1 | tee "$log"
  code=${PIPESTATUS[0]}
  if [ "$code" != 0 ]; then # the container goes at the end: show sync's logs now
    find /tmp -maxdepth 1 -name '*sync*.log' -newer /tmp/suite-start | while read -r f; do
      echo "--- $f"; cat "$f"
    done
  fi
  counts=$(grep -E '^[0-9]+ passed, [0-9]+ failed$' "$log" | tail -1)
  result[$s]="${counts:-no counts}, exit $code"
  [ "$code" = 0 ] || failed=1
done

echo; echo "=== summary"
for s in "${suites[@]}"; do printf '%-6s %s\n' "$s" "${result[$s]}"; done
exit $failed
