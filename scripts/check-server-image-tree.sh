#!/bin/sh

# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
# Check that the server image's runtime user can write to its key directory and
# to nothing else under /app, and that its home directory is private and works
# for borg (see the end of Dockerfile.server).
# Runs inside a server container, as the runtime user:
#   docker compose exec -T --user assimilate server sh -s < scripts/check-server-image-tree.sh

set -eu

SSH_DIR=/app/ssh
HOME_DIR=/var/lib/assimilate

fail() {
    echo "ERROR: $1" >&2
    exit 1
}

[ "$(id -u)" -ne 0 ] || fail "run this as the server's runtime user, not as root"
[ "$HOME" = "$HOME_DIR" ] || fail "HOME is $HOME, not $HOME_DIR"
# This shell got its HOME from Docker, the server got its own from gosu.
server=$(readlink /proc/1/exe) || fail "the main process does not run as the runtime user"
[ "$server" = /app/server ] || fail "the main process is $server, not the server"
server_home=$(tr '\0' '\n' < /proc/1/environ | sed -n 's/^HOME=//p')
[ "$server_home" = "$HOME_DIR" ] || fail "the server's HOME is $server_home, not $HOME_DIR"
# ssh ignores HOME and asks the user database.
passwd_home=$(getent passwd "$(id -u)" | cut -d: -f6)
[ "$passwd_home" = "$HOME_DIR" ] || fail "the home in /etc/passwd is $passwd_home, not $HOME_DIR"
[ "$(stat -c '%U %a' "$HOME_DIR")" = "$(id -un) 700" ] || fail "$HOME_DIR is not private to the runtime user"

# An owner can always make its files writable again, so ownership counts as
# much as the mode.
writable=$(find /app -path "$SSH_DIR" -prune -o \( -writable -o ! -user root \) -print)
[ -z "$writable" ] || fail "the runtime user can change these:
$writable"

unreadable=$(find /app -path "$SSH_DIR" -prune -o ! -readable -print)
[ -z "$unreadable" ] || fail "the runtime user cannot read these:
$unreadable"

for dir in "$SSH_DIR" "$HOME_DIR" "$HOME_DIR/.ssh"; do
    probe=$(mktemp "$dir/.write-check.XXXXXX") || fail "the runtime user cannot write to $dir"
    rm "$probe"
done

# borg has to create its cache and security files under HOME by itself.
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
borg init --encryption none "$repo/r"
borg create "$repo/r::check" /app/server
borg check "$repo/r"
for dir in .cache .config; do
    [ -d "$HOME_DIR/$dir/borg" ] || fail "borg did not use $HOME_DIR/$dir"
done
BORG_DELETE_I_KNOW_WHAT_I_AM_DOING=YES borg delete "$repo/r"

echo "Under /app, the runtime user can write only to $SSH_DIR; its home is $HOME_DIR"
