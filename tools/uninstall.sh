#!/usr/bin/env bash
# Undo tools/install.sh: stop and disable every rex-herdr-cli sync unit, remove
# their Herdr machines (all machines on the `rex-local` SSH host) and env
# files, stop their Herdr sessions, unlink the unit, uninstall the binary and
# remove the `Host rex-local` block from ~/.ssh/config (after a backup).
# Rex sessions are not touched. Keys in ~/.config/rex-herdr/ssh and the
# hidden-session lists in ~/.local/state/rex-herdr-cli are kept unless --purge.
#
#   tools/uninstall.sh [--dry-run] [--purge]
set -euo pipefail

usage() {
	sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
}

DRY=0
PURGE=0
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) DRY=1 ;;
	--purge) PURGE=1 ;;
	-h | --help) usage; exit 0 ;;
	*) usage >&2; exit 2 ;;
	esac
	shift
done

UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/rex-herdr-cli"
SSH_DIR="$HOME/.config/rex-herdr/ssh"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/rex-herdr-cli"
SSH_CONFIG="$HOME/.ssh/config"

step() { printf '\n== %s\n' "$*"; }
say() { printf '   %s\n' "$*"; }
run() {
	printf '   +'; printf ' %q' "$@"; printf '\n'
	[ "$DRY" = 1 ] || "$@"
}
# Like run, but a failure is reported and the uninstall goes on.
try() {
	printf '   +'; printf ' %q' "$@"; printf '\n'
	[ "$DRY" = 1 ] || "$@" || say "(failed, continuing)"
}

[ "$DRY" = 1 ] && printf 'Dry run: nothing is changed.\n'

# Herdr sessions with a sync unit: from enabled units and env files.
sessions=$(
	{
		find "$UNIT_DIR" -name 'rex-herdr-cli-sync@?*.service' -printf '%f\n' 2>/dev/null |
			sed 's/^rex-herdr-cli-sync@\(.*\)\.service$/\1/'
		find "$CONF_DIR" -maxdepth 1 -name '*.env' -printf '%f\n' 2>/dev/null | sed 's/\.env$//'
	} | sort -u | grep -vx default || true
)

step "Sync units"
if [ -z "$sessions" ]; then say "none"; fi
for session in $sessions; do
	try systemctl --user disable --now "rex-herdr-cli-sync@$session.service"
done
link="$UNIT_DIR/rex-herdr-cli-sync@.service"
if [ -L "$link" ]; then
	run rm "$link"
elif [ -e "$link" ]; then
	say "keep: $link is not a link made by install.sh"
fi
try systemctl --user daemon-reload

step "Herdr machines on rex-local"
# `herdr machine list`: id, label, SSH target, session, enabled (tab-separated).
ids=$(herdr machine list 2>/dev/null | awk -F'\t' '$3 == "rex-local" {print $1}' || true)
if [ -z "$ids" ]; then say "none"; fi
for id in $ids; do
	try herdr machine remove "$id"
done
for session in $sessions; do
	try herdr --session "$session" server stop
done

step "Env files"
for session in $sessions; do
	if [ -f "$CONF_DIR/$session.env" ]; then run rm "$CONF_DIR/$session.env"; fi
done

step "Binary"
if [ -e "$HOME/.local/bin/rex-herdr-cli" ]; then
	command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
	try cargo uninstall --root "$HOME/.local" rex-herdr-cli
else
	say "not installed"
fi

step "SSH host rex-local"
if [ -f "$SSH_CONFIG" ] && grep -qx 'Host rex-local' "$SSH_CONFIG"; then
	backup="$SSH_CONFIG.bak-rex-local-uninstall-$(date +%Y%m%d)"
	[ ! -e "$backup" ] || backup="$backup-$(date +%H%M%S)"
	run cp -p "$SSH_CONFIG" "$backup"
	say "remove the 'Host rex-local' block (and install.sh's comment above it) from $SSH_CONFIG"
	if [ "$DRY" = 0 ]; then
		# Drops the two comment lines install.sh writes, the blank lines just
		# before them, and the Host block up to the next Host or Match line.
		# Blank and comment lines at the end of the block stay with the next one.
		awk '
			function flush() { printf "%s", held; held = "" }
			function drop_blank_tail() {
				if (held ~ /^[[:space:]]*$/) held = ""; else sub(/(\n[[:space:]]*)*\n$/, "\n", held)
			}
			/^# rex-herdr(-cli)?: local Herdr machine/ || /^# Undo: delete this block and ~\/\.config\/rex-herdr\/ssh/ { drop_blank_tail(); next }
			/^Host rex-local$/ { skip = 1; drop_blank_tail(); next }
			/^[[:space:]]*$/ || /^[[:space:]]*#/ { held = held $0 "\n"; next }
			skip && tolower($1) != "host" && tolower($1) != "match" { held = ""; next }
			{ skip = 0; flush(); print }
			END { if (!skip) flush() }
		' "$backup" >"$SSH_CONFIG.rex-herdr-cli-tmp"
		# Rewrite in place: keeps the file's mode, and a symlinked config.
		cat "$SSH_CONFIG.rex-herdr-cli-tmp" >"$SSH_CONFIG"
		rm "$SSH_CONFIG.rex-herdr-cli-tmp"
	fi
else
	say "no 'Host rex-local' block in $SSH_CONFIG"
fi

if [ "$PURGE" = 1 ]; then
	step "Purge keys and state"
	[ ! -d "$SSH_DIR" ] || run rm -r "$SSH_DIR"
	[ ! -d "$STATE_DIR" ] || run rm -r "$STATE_DIR"
	if [ -d "$CONF_DIR" ] && [ -z "$(ls -A "$CONF_DIR")" ]; then run rmdir "$CONF_DIR"; fi
else
	step "Kept"
	[ ! -d "$SSH_DIR" ] || say "$SSH_DIR (keys; --purge removes them)"
	[ ! -d "$STATE_DIR" ] || say "$STATE_DIR (hidden-session lists; --purge removes them)"
fi
