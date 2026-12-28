#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Starts the desktop app's container, built from Dockerfile.desktop, on the
# desktop of the user who runs it. Arguments go to "docker run". To back up,
# or keep a repository in, a folder outside the home directory, mount it at
# its own path:
#
#   run-desktop.sh -v /mnt/data:/mnt/data
#
# The app runs as the calling user and gets their home directory, display and
# session bus. The bus leads to the keyring, which keeps the app's secrets.
# "Docker" in docs/desktop.md says what that means.
set -euo pipefail

IMAGE="${ASSIMILATE_DESKTOP_IMAGE:-assimilate-desktop}"
NAME="${ASSIMILATE_DESKTOP_CONTAINER:-assimilate-desktop}"

fail() {
    echo "error: $*" >&2
    exit 1
}

USER_ID="$(id -u)"
# PostgreSQL refuses to run as root, and root has no keyring.
[ "$USER_ID" -ne 0 ] || fail "run this as the user of the desktop, not as root"
RUNTIME_DIR="${XDG_RUNTIME_DIR:?is not set: run this in a desktop session}"
BUS="$RUNTIME_DIR/bus"
[ -S "$BUS" ] || fail "there is no session bus at $BUS, so the app can't reach the keyring"

# Said here because Docker would only complain about the name.
if docker container inspect "$NAME" >/dev/null 2>&1; then
    fail "Assimilate is already running. Open its window from the tray icon, or quit it there first"
fi

# A data folder of its own: PostgreSQL can't see from in here whether an app
# installed as a package is using the usual one.
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/assimilate-docker"
# Made here because Docker makes missing folders as root. The desktop reads
# the tray icon's picture from the second.
mkdir -p "$DATA" "$RUNTIME_DIR/tray-icon"

TIME_ZONE="$(realpath /etc/localtime)"
case "$TIME_ZONE" in
*/zoneinfo/*) TIME_ZONE="${TIME_ZONE#*/zoneinfo/}" ;;
# A copy of the zone's file doesn't say which zone it is.
*) TIME_ZONE="$(cat /etc/timezone 2>/dev/null || echo UTC)" ;;
esac
printf '%s\n' "$TIME_ZONE" >"$DATA/timezone"

# borg removes a repository lock whose process is gone, and it looks for that
# process by id on the computer the lock names. Process ids in the container
# are not the computer's, so borg in there must not pass for borg out here.
# A digest, because it ends up in the repository.
BORG_HOST_ID="assimilate-docker-$(sha256sum </etc/machine-id | cut -c -32)"

args=(
    --detach --rm --init --name "$NAME"
    # Quitting waits for borg and the database.
    --stop-timeout 60
    --user "$USER_ID:$(id -g)"
    --cap-drop ALL
    --security-opt no-new-privileges
    # AppArmor would keep the app off the session bus, SELinux off the home
    # directory. The other limits of a container stay.
    --security-opt apparmor=unconfined
    --security-opt label=disable
    # The app names the computer's agent after it, and the X server's cookie
    # is for this name.
    --hostname "$(uname -n)"
    --shm-size 1g
    --tmpfs "$RUNTIME_DIR:mode=0700,uid=$USER_ID,gid=$(id -g)"
    --env "HOME=$HOME"
    --env "XDG_RUNTIME_DIR=$RUNTIME_DIR"
    --env "DBUS_SESSION_BUS_ADDRESS=unix:path=$BUS"
    --env "ASSIMILATE_DESKTOP_DATA_DIR=$DATA"
    --env "BORG_HOST_ID=$BORG_HOST_ID"
    --env "TZ=$TIME_ZONE"
    --volume "$DATA/timezone:/etc/timezone:ro"
    # PostgreSQL and ssh look the user up, and borg records owners by name.
    --volume /etc/passwd:/etc/passwd:ro
    --volume /etc/group:/etc/group:ro
    --volume "$HOME:$HOME"
    # XDG_DATA_HOME can be outside the home directory.
    --volume "$DATA:$DATA"
    --volume "$BUS:$BUS"
    --volume "$RUNTIME_DIR/tray-icon:$RUNTIME_DIR/tray-icon"
)
for group in $(id -G); do
    args+=(--group-add "$group")
done

wayland="$RUNTIME_DIR/${WAYLAND_DISPLAY:-}"
if [ -S "$wayland" ]; then
    args+=(--env "WAYLAND_DISPLAY=$WAYLAND_DISPLAY" --volume "$wayland:$wayland")
fi
if [ -n "${DISPLAY:-}" ]; then
    args+=(--env "DISPLAY=$DISPLAY" --volume /tmp/.X11-unix:/tmp/.X11-unix:ro)
    if [ -f "${XAUTHORITY:=$HOME/.Xauthority}" ]; then
        args+=(--env XAUTHORITY=/tmp/.Xauthority --volume "$XAUTHORITY:/tmp/.Xauthority:ro")
    fi
elif [ ! -S "$wayland" ]; then
    fail "there is no display: neither WAYLAND_DISPLAY nor DISPLAY leads to one"
fi

exec docker run "${args[@]}" "$@" "$IMAGE"
