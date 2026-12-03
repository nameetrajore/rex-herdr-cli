#!/usr/bin/env bash
# Run the end-to-end checks in a container, isolated from this machine's
# Rex and Herdr: the container runs its own Rex servers and Herdr, as its own
# user with its own HOME and XDG dirs, and has no network. Nothing is shared
# with the host but a copy of this checkout (built into the image) and the
# Rex and Herdr binaries, mounted read-only.
#
#   tools/contained-test.sh                # every suite
#   tools/contained-test.sh m2 m3          # some: m1 m2 own m3 agent keys m4
#
# REX_BIN and HERDR_BIN choose the binaries (default: rex and herdr on PATH).
# They must run on the image's glibc (Debian trixie, 2.41). REX_TERMINFO is
# the directory holding Rex's terminfo entries r/rex and x/xterm-rex (default
# /usr/share/terminfo). Uses podman (rootless), or $CONTAINER_CMD.
#
# The image (rex-herdr-cli-contained) holds no Rex: Rex isn't redistributable.
# Don't push it anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."
REX_BIN=$(readlink -f "${REX_BIN:-$(command -v rex)}")
HERDR_BIN=$(readlink -f "${HERDR_BIN:-$(command -v herdr)}")
REX_TERMINFO=${REX_TERMINFO:-/usr/share/terminfo}
ENGINE=${CONTAINER_CMD:-podman}
IMAGE=rex-herdr-cli-contained

for b in "$REX_BIN" "$HERDR_BIN"; do
  [ -f "$b" ] && [ -x "$b" ] || { echo "not an executable file: $b" >&2; exit 2; }
done

# Build context: the files git knows or would add (not tools/local.env,
# target/ or anything else ignored).
ctx=$(mktemp -d /tmp/rh-contained.XXXX)
trap 'rm -rf "$ctx"' EXIT
git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do
  [ -e "$f" ] && printf '%s\0' "$f"
done | tar --null -T - -cf - | tar -xf - -C "$ctx"
echo "building $IMAGE"
old=$("$ENGINE" image inspect -f '{{.Id}}' "$IMAGE" 2>/dev/null || true)
"$ENGINE" build -t "$IMAGE" -f tools/contained/Containerfile "$ctx" > "$ctx.log" 2>&1 \
  || { cat "$ctx.log"; rm -f "$ctx.log"; exit 2; }
rm -f "$ctx.log"
# The last build, if this one replaced it.
[ -z "$old" ] || [ "$old" = "$("$ENGINE" image inspect -f '{{.Id}}' "$IMAGE")" ] || "$ENGINE" rmi "$old" >/dev/null 2>&1 || true

mounts=(-v "$REX_BIN:/usr/local/bin/rex:ro" -v "$HERDR_BIN:/usr/local/bin/herdr:ro")
for t in r/rex x/xterm-rex; do
  [ -f "$REX_TERMINFO/$t" ] && mounts+=(-v "$REX_TERMINFO/$t:/usr/share/terminfo/$t:ro")
done
# Only those files go in, read-only: never a socket or a directory, and
# nothing from a runtime dir such as /run/user/<uid>, where the host's Rex
# and Herdr sockets are. The container also has no network.
for m in "${mounts[@]}"; do
  [ "$m" = -v ] && continue
  src=${m%%:*}
  case $src in /run/* | /var/run/*) echo "refusing to mount $src into the container" >&2; exit 2 ;; esac
  [ -f "$src" ] || { echo "refusing to mount $src: not a regular file" >&2; exit 2; }
done

rev=$(git describe --always --dirty 2>/dev/null || echo unknown)
env=(-e REX_HERDR_REVISION="$rev")
# REX_HERDR_DEBUG (set at all) makes sync log with times (src/sync.rs).
[ -z "${REX_HERDR_DEBUG+set}" ] || env+=(-e REX_HERDR_DEBUG="$REX_HERDR_DEBUG")
"$ENGINE" run --rm --network none --init "${env[@]}" "${mounts[@]}" "$IMAGE" "$@"
