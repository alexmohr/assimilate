#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Smoke-tests the desktop app as a Flatpak or in its container: the bundled
# server, agent and PostgreSQL bring the stack up in there, and so does the
# app itself, with a window and a keychain.
#
#   scripts/test-desktop-sandbox.sh flatpak APP.flatpak TESTS
#   scripts/test-desktop-sandbox.sh docker IMAGE TESTS
#
# "TESTS" holds desktop-core's compiled tests, as for
# scripts/test-desktop-package.sh. Needs Xvfb, dbus-daemon and gnome-keyring,
# and must not run as root, like the app. Uses a home directory of its own.
set -euo pipefail

USAGE="usage: $0 flatpak|docker <bundle or image> <tests>"
KIND="${1:?$USAGE}"
APP="${2:?$USAGE}"
TESTS="$(realpath "${3:?$USAGE}")"
SCRIPTS="$(dirname "$(realpath "$0")")"
APP_ID=io.mohr.assimilate

# A display of its own, with a cookie to get in, as on a real desktop.
[ -n "${DISPLAY:-}" ] || exec xvfb-run -a "$0" "$@"

# Below the real home directory: the Flatpak sees a /tmp of its own.
WORK="$(mktemp -d -p "$HOME")"
export HOME="$WORK/home" XDG_RUNTIME_DIR="$WORK/run"
unset XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME WAYLAND_DISPLAY
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"

# in_sandbox runs a program beside the app, with TESTS at its own path, and
# in_app one that sees the files the way the app does.
case "$KIND" in
flatpak)
    APP="$(realpath "$APP")"
    PREFIX=/app
    DATA="$HOME/.var/app/$APP_ID/data/assimilate"
    install_app() {
        flatpak --user remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
        flatpak --user install --noninteractive "$APP"
    }
    in_sandbox() { flatpak run --filesystem="$TESTS:ro" --command="$1" "$APP_ID" "${@:2}"; }
    in_app() { flatpak run --command="$1" "$APP_ID" "${@:2}"; }
    start_app() { flatpak run "$APP_ID" >>"$WORK/app.log" 2>&1 & }
    app_runs() { grep -qx "$APP_ID" <<<"$(flatpak ps --columns=application)"; }
    kill_app() { flatpak kill "$APP_ID"; }
    quit_app() { pkill -TERM -u "$(id -u)" -x assimilate-desk; }
    ;;
docker)
    PREFIX=/usr
    # Outside the home directory, which the script has to mount as well.
    export XDG_DATA_HOME="$WORK/data"
    mkdir "$XDG_DATA_HOME"
    DATA="$XDG_DATA_HOME/assimilate-docker"
    SECOND=second-assimilate
    install_app() { docker image inspect --format '{{.Id}}' "$APP"; }
    in_sandbox() {
        docker run --rm --init --user "$(id -u):$(id -g)" --env HOME=/tmp \
            --volume /etc/passwd:/etc/passwd:ro --volume "$TESTS:$TESTS:ro" \
            --entrypoint "$1" "$APP" "${@:2}"
    }
    in_app() { docker exec assimilate-desktop "$@"; }
    start_app() { ASSIMILATE_DESKTOP_IMAGE="$APP" "$SCRIPTS/../packaging/docker/run-desktop.sh"; }
    app_runs() { [ -n "$(docker ps --all --quiet --filter name=assimilate-desktop)" ]; }
    kill_app() { docker kill assimilate-desktop; }
    quit_app() { docker stop assimilate-desktop; }
    ;;
*)
    echo "$USAGE" >&2
    exit 2
    ;;
esac

LOGS="$DATA/logs"
BORG="$PREFIX/lib/Assimilate/borg/borg.exe"

step() { echo "==> $*"; }
fail() {
    echo "FAIL: $*" >&2
    tail -n 50 "$LOGS"/*.log "$WORK"/*.log >&2 2>/dev/null || true
    exit 1
}
# Runs the rest of the line once a second until it succeeds, $1 times at most.
wait_for() {
    for _ in $(seq "$1"); do
        if "${@:2}"; then return 0; fi
        sleep 1
    done
    return 1
}
app_is_gone() { ! app_runs; }
cleanup() {
    if [ "$KIND" = docker ]; then docker kill "$SECOND" >/dev/null 2>&1 || true; fi
    if app_runs; then kill_app && wait_for 30 app_is_gone; fi || true
    [ -z "${KEYRING_BUS:-}" ] || kill "$KEYRING_BUS" || true
    # The app can make the bus start the document portal, which mounts this. It
    # goes with the bus, but maybe not before the folder is deleted.
    fusermount3 -uzq "$XDG_RUNTIME_DIR/doc" || true
    rm -rf "$WORK"
}
trap cleanup EXIT

# How often the server saw the app's agent connect.
connections() { cat "$LOGS/server.log" 2>/dev/null | grep -c 'agent connected' || true; }
connected_since() { [ "$(connections)" -gt "$1" ]; }
# Starts the app and waits until its window shows the running server.
start_and_wait() {
    local before
    before="$(connections)"
    start_app
    wait_for 120 connected_since "$before" || fail "the app's agent did not connect"
    # It signs the window in after that, and says so if it can't.
    sleep 5
    app_runs || fail "the app did not keep running"
    if grep ERROR "$LOGS/desktop.log"; then fail "the app reported an error"; fi
}

step "Install"
install_app

step "Every library is there"
# shellcheck disable=SC2016 # expanded in the sandbox
in_sandbox bash -c '
    # The app loads the last one itself, for the tray icon.
    for file in "$1"/bin/assimilate-{desktop,server,agent} "$1"/lib/Assimilate/postgres/bin/* \
        $(find "$1/lib" -name libayatana-appindicator3.so.1); do
        if ldd "$file" | grep "not found"; then echo "$file misses a library"; exit 1; fi
    done
    # borg reaches remote repositories through ssh.
    command -v ssh && "$2" --version' bash "$PREFIX" "$BORG" || fail "something is missing"

step "The bundled server, agent and PostgreSQL bring the stack up"
for test in desktop_runtime embedded_postgres; do
    in_sandbox env ASSIMILATE_TEST_SERVER_BIN="$PREFIX/bin/assimilate-server" \
        ASSIMILATE_TEST_AGENT_BIN="$PREFIX/bin/assimilate-agent" \
        ASSIMILATE_TEST_PG_INSTALL_DIR="$PREFIX/lib/Assimilate/postgres" \
        "$TESTS/$test" --ignored --test-threads=1
done

step "The app starts with a window and a keychain"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
KEYRING_BUS="$(dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --fork --print-pid)"
# A throwaway keyring with a fixed, meaningless password, for this test only.
echo -n ci | gnome-keyring-daemon --unlock --components=secrets >/dev/null
start_and_wait

step "borg reads, keeps and restores the user's files at their own paths"
mkdir "$HOME/documents"
echo precious >"$HOME/documents/file"
in_app "$BORG" init --encryption none "$HOME/repository"
in_app "$BORG" create "$HOME/repository::archive" "$HOME/documents"
rm "$HOME/documents/file"
# shellcheck disable=SC2016 # expanded in the sandbox
in_app sh -c 'cd / && "$1" extract "$2"' sh "$BORG" "$HOME/repository::archive"
grep -qx precious "$HOME/documents/file" || fail "the file was not restored"

step "A second copy leaves the first one alone"
case "$KIND" in
flatpak)
    start_app
    wait_for 60 grep -q 'already running' "$LOGS/desktop.log" ||
        fail "the second copy did not notice the first one"
    # The next steps look for errors of their own.
    : >"$LOGS/desktop.log"
    ;;
docker)
    if start_app 2>"$WORK/second.log"; then fail "a second container started"; fi
    grep -q 'already running' "$WORK/second.log" || fail "the script did not say why"
    # Under another name it gets as far as the app, which has to notice.
    ASSIMILATE_DESKTOP_CONTAINER="$SECOND" start_app
    wait_for 60 grep -q 'already running' "$LOGS/desktop.log" ||
        fail "the second copy did not notice the first one"
    docker kill "$SECOND" || true
    # The next steps look for errors of their own.
    : >"$LOGS/desktop.log"
    ;;
esac

step "The app starts again after a crash"
kill_app
wait_for 30 app_is_gone || fail "the app did not go away"
[ -e "$DATA/postgres/postmaster.pid" ] || fail "that was no crash"
start_and_wait

step "It stops in order when asked to"
quit_app
wait_for 60 app_is_gone || fail "the app did not stop"
[ ! -e "$DATA/postgres/postmaster.pid" ] || fail "the database was not stopped"
echo "PASS: $KIND"
