#!/usr/bin/env bash
# Install rex-herdr-cli for this user: the binary, the private `rex-local` SSH host
# (Herdr machines are SSH-only), one Herdr machine and one sync unit per Rex
# server. Safe to run again; it changes only what is missing or different.
#
#   tools/install.sh [--dry-run] [--server NAME=ADDRESS]...
#
# NAME gives the Herdr session `rex-NAME`. ADDRESS is a Rex server as `-S`
# takes it (`wss://host`, a bare tailnet host, a socket path), or `local`.
# Without --server: `--server local=local` (Herdr session rex-local).
set -euo pipefail

usage() {
	sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
}

DRY=0
SERVERS=()
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) DRY=1 ;;
	--server)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		SERVERS+=("$2")
		shift
		;;
	--server=*) SERVERS+=("${1#--server=}") ;;
	-h | --help) usage; exit 0 ;;
	*) usage >&2; exit 2 ;;
	esac
	shift
done
[ ${#SERVERS[@]} -gt 0 ] || SERVERS=(local=local)

REPO=$(cd "$(dirname "$0")/.." && pwd)
UNIT_SRC="$REPO/systemd/rex-herdr-cli-sync@.service"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/rex-herdr-cli"
# Keep the private SSH identity at its existing path across the rename.
SSH_DIR="$HOME/.config/rex-herdr/ssh"
SSH_CONFIG="$HOME/.ssh/config"

step() { printf '\n== %s\n' "$*"; }
say() { printf '   %s\n' "$*"; }
run() {
	printf '   +'; printf ' %q' "$@"; printf '\n'
	[ "$DRY" = 1 ] || "$@"
}
die() {
	printf 'install.sh: %s\n' "$*" >&2
	exit 1
}

# write_file PATH MODE CONTENT: write only if missing or different.
write_file() {
	local path=$1 mode=$2 content=$3
	if [ -f "$path" ] && [ "$(cat "$path")" = "$content" ]; then
		say "unchanged: $path"
		return
	fi
	if [ -e "$path" ]; then say "update: $path"; else say "create: $path"; fi
	[ "$DRY" = 1 ] && return
	printf '%s\n' "$content" >"$path"
	chmod "$mode" "$path"
}

# Check every server spec before changing anything.
for spec in "${SERVERS[@]}"; do
	case "$spec" in
	*=?*) ;;
	*) die "--server wants NAME=ADDRESS, got '$spec'" ;;
	esac
	name=${spec%%=*}
	case "$name" in
	'' | *[!A-Za-z0-9_-]*) die "server name '$name': use letters, digits, - and _" ;;
	esac
	[ "rex-$name" != default ] || die "never use the Herdr session 'default'"
done

[ "$DRY" = 1 ] && printf 'Dry run: nothing is changed.\n'

step "Requirements"
# Collect every missing piece first, so one run lists them all.
missing=()
need() { missing+=("$*"); say "missing: $*"; }
command -v cargo >/dev/null || [ -x "$HOME/.cargo/bin/cargo" ] || need "cargo: install Rust with rustup (https://rustup.rs)"
command -v cc >/dev/null || need "cc: a C compiler and linker for the Rust build (e.g. build-essential, base-devel or gcc)"
if command -v herdr >/dev/null; then
	say "herdr: $(herdr --version 2>/dev/null || echo unknown) (tested with 0.9.5)"
else
	need "herdr: install Herdr (https://herdr.dev) so that it is on PATH"
fi
command -v ssh >/dev/null || need "ssh: the OpenSSH client (Herdr reaches its machines over SSH)"
command -v ssh-keygen >/dev/null || need "ssh-keygen: part of the OpenSSH client"
SSHD=/usr/bin/sshd
[ -x "$SSHD" ] || SSHD=/usr/sbin/sshd
if [ -x "$SSHD" ]; then
	say "sshd: $SSHD (only run as you, over a pipe; the system service is not needed)"
else
	need "sshd: not in /usr/bin or /usr/sbin; install the OpenSSH server package (its service can stay disabled)"
fi
if ! command -v systemctl >/dev/null; then
	need "systemd: systemctl not found; the sync units need a systemd user manager"
elif ! systemctl --user show-environment >/dev/null 2>&1; then
	need "systemd user manager: \`systemctl --user\` doesn't work here (no login session, or a container without systemd); the sync units need it"
elif ! systemctl --user is-active --quiet graphical-session.target; then
	say "note: graphical-session.target is not active; rex-herdr-cli-sync@.service starts with it,"
	say "      so sync waits for a desktop login. On a server without a desktop see"
	say "      systemd/rex-herdr-cli-sync-headless@.service."
fi
for spec in "${SERVERS[@]}"; do
	if [ "${spec#*=}" = local ] && [ ! -S "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/rex/server.sock" ]; then
		say "note: no local Rex server socket (${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/rex/server.sock); sync can't mirror it until Rex runs there"
	fi
done
if [ ${#missing[@]} -gt 0 ]; then
	[ "$DRY" = 1 ] || die "${#missing[@]} requirement(s) missing (listed above); nothing was changed"
	say "a real run would stop here: ${#missing[@]} requirement(s) missing; the steps it would take follow"
fi

for spec in "${SERVERS[@]}"; do
	for template in rex-herdr-sync rex-herdr-sync-headless; do
		unit="$template@rex-${spec%%=*}.service"
		if systemctl --user is-active --quiet "$unit" || systemctl --user is-enabled --quiet "$unit"; then
			die "old unit $unit is active or enabled; see the README migration steps"
		fi
	done
done

step "Binary: cargo install to ~/.local"
command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
run cargo install --locked --path "$REPO" --root "$HOME/.local"

step "Private SSH host rex-local ($SSH_DIR)"
if [ ! -d "$SSH_DIR" ]; then
	run mkdir -p "$SSH_DIR"
	run chmod 700 "${SSH_DIR%/*}" "$SSH_DIR"
fi
for key in host_ed25519 id_ed25519; do
	if [ -f "$SSH_DIR/$key" ]; then
		say "keep: $SSH_DIR/$key"
	else
		run ssh-keygen -q -t ed25519 -N '' -C rex-local -f "$SSH_DIR/$key"
	fi
done
if [ "$DRY" = 1 ] && [ ! -f "$SSH_DIR/id_ed25519.pub" ]; then
	say "would write authorized_keys and known_hosts from the new keys"
else
	write_file "$SSH_DIR/authorized_keys" 600 "$(cat "$SSH_DIR/id_ed25519.pub")"
	write_file "$SSH_DIR/known_hosts" 644 "rex-local $(awk '{print $1, $2}' "$SSH_DIR/host_ed25519.pub")"
fi
write_file "$SSH_DIR/sshd_config" 644 "# Private sshd for the rex-local Herdr machine. Started per connection by
# ssh's ProxyCommand (sshd -i); it never listens on a port.
HostKey $SSH_DIR/host_ed25519
AuthorizedKeysFile $SSH_DIR/authorized_keys
AllowUsers $(id -un)
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PermitRootLogin no
PidFile none
AllowAgentForwarding no
X11Forwarding no
PrintMotd no
LogLevel ERROR"

if [ -f "$SSH_CONFIG" ] && grep -qx 'Host rex-local' "$SSH_CONFIG"; then
	say "unchanged: $SSH_CONFIG already has 'Host rex-local'"
else
	backup=
	if [ -f "$SSH_CONFIG" ]; then
		backup="$SSH_CONFIG.bak-rex-local-$(date +%Y%m%d)"
		[ ! -e "$backup" ] || backup="$backup-$(date +%H%M%S)"
		run cp -p "$SSH_CONFIG" "$backup"
	else
		run mkdir -p "$HOME/.ssh"
		run chmod 700 "$HOME/.ssh"
	fi
	say "append 'Host rex-local' to $SSH_CONFIG"
	if [ "$DRY" = 0 ]; then
		{
			[ ! -s "$SSH_CONFIG" ] || printf '\n'
			cat <<EOF
# rex-herdr-cli: local Herdr machine over a pipe to a private sshd (no network port).
# Undo: delete this block and ~/.config/rex-herdr/ssh/, then \`herdr machine remove rex-local\`.
Host rex-local
    ProxyCommand $SSHD -i -f ~/.config/rex-herdr/ssh/sshd_config
    HostKeyAlias rex-local
    UserKnownHostsFile ~/.config/rex-herdr/ssh/known_hosts
    StrictHostKeyChecking yes
    IdentityFile ~/.config/rex-herdr/ssh/id_ed25519
    IdentitiesOnly yes
EOF
		} >>"$SSH_CONFIG"
		[ -n "$backup" ] || chmod 600 "$SSH_CONFIG"
	fi
fi

step "systemd unit: $UNIT_DIR/rex-herdr-cli-sync@.service -> $UNIT_SRC"
link="$UNIT_DIR/rex-herdr-cli-sync@.service"
if [ -L "$link" ] && [ "$(readlink "$link")" = "$UNIT_SRC" ]; then
	say "unchanged: link already points there"
else
	[ ! -e "$link" ] || [ -L "$link" ] || die "$link is a regular file; move it away first"
	run mkdir -p "$UNIT_DIR"
	run ln -sfn "$UNIT_SRC" "$link"
fi
run systemctl --user daemon-reload

machines=$(herdr machine list 2>/dev/null || true)
for spec in "${SERVERS[@]}"; do
	name=${spec%%=*}
	address=${spec#*=}
	session="rex-$name"
	unit="rex-herdr-cli-sync@$session.service"
	step "Server $name: Herdr session $session, Rex server $address"

	if [ "$address" = local ]; then
		content="# $session: the local Rex server (no REX_SERVER)."
	else
		content="REX_SERVER=$address"
	fi
	[ -d "$CONF_DIR" ] || run mkdir -p "$CONF_DIR"
	write_file "$CONF_DIR/$session.env" 644 "$content"

	# `herdr machine list`: id, label, SSH target, session, enabled (tab-separated).
	if printf '%s\n' "$machines" | awk -F'\t' -v s="$session" '$3 == "rex-local" && $4 == s {f=1} END {exit !f}'; then
		say "unchanged: Herdr machine for rex-local/$session exists"
	else
		run herdr machine add rex-local --label "$session" --remote-session "$session"
	fi

	run systemctl --user enable "$unit"
	# Restart so a running sync picks up the new binary; starts it otherwise.
	run systemctl --user restart "$unit"
done

step "Done"
case ":$PATH:" in
*":$HOME/.local/bin:"*) ;;
*) say "note: ~/.local/bin is not on your PATH; add it to run rex-herdr-cli by name" ;;
esac
say "Check: systemctl --user status 'rex-herdr-cli-sync@*'; rex-herdr-cli verify --herdr-session <session>"
