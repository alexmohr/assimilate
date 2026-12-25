#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Installs the desktop app in a container of another distribution, the way a
# user does, and smoke-tests it there: the server, the agent and PostgreSQL
# bring the whole stack up, and so does the app itself, with a window and a
# keychain.
#
#   scripts/test-desktop-package.sh dist tests fedora:44
#
# "dist" holds the .rpm, which Fedora installs, or the .deb and the PKGBUILD
# of scripts/arch_pkgbuild.py, from which Arch Linux builds its package.
# "tests" holds desktop-core's compiled desktop_runtime and embedded_postgres
# tests, the ones that also test the installers on the build machine.
# DOCKER_RUN_ARGS adds options to "docker run".
set -euo pipefail

if [ "${1:-}" != --inside ]; then
    USAGE="usage: $0 <packages> <tests> <image>"
    PACKAGES="$(realpath "${1:?$USAGE}")"
    TESTS="$(realpath "${2:?$USAGE}")"
    IMAGE="${3:?$USAGE}"
    SCRIPTS="$(dirname "$(realpath "$0")")"

    read -ra RUN_ARGS <<<"${DOCKER_RUN_ARGS:-}"
    docker run --rm --init -v "$PACKAGES:/smoke/packages:ro" -v "$TESTS:/smoke/tests:ro" \
        -v "$SCRIPTS:/smoke/scripts:ro" "${RUN_ARGS[@]}" "$IMAGE" \
        bash /smoke/scripts/test-desktop-package.sh --inside
    echo "PASS: $IMAGE"
    exit 0
fi

APP=/usr/lib/Assimilate
DATA=/home/tester/data
LOGS="$DATA/logs"

fail() {
    echo "FAIL: $*" >&2
    tail -n 50 "$LOGS"/*.log /home/tester/app.log >&2 2>/dev/null || true
    exit 1
}
step() { echo "==> $*"; }
as_tester() { runuser -u tester -- env HOME=/home/tester "$@"; }

useradd -m tester

if command -v dnf >/dev/null; then
    step "Install the .rpm"
    dnf install -y -q /smoke/packages/*.rpm
    install_tools() { dnf install -y -q xorg-x11-server-Xvfb xorg-x11-xauth gnome-keyring dbus-daemon procps-ng util-linux; }
elif command -v pacman >/dev/null; then
    step "Build the package from the PKGBUILD"
    pacman -Syu --noconfirm --noprogressbar --needed base-devel
    # makepkg refuses to run as root. It finds the .deb next to the PKGBUILD
    # and checks it like a download.
    install -d -o tester /home/tester/build
    install -o tester -m 644 /smoke/packages/*.deb /smoke/packages/*.PKGBUILD /home/tester/build/
    (
        cd /home/tester/build
        # --nodeps: tester can't install the dependencies; pacman -U below does.
        as_tester makepkg --nodeps -p ./*.PKGBUILD
        step "Install the package"
        pacman -U --noconfirm --noprogressbar ./*.pkg.tar*
    )
    install_tools() { pacman -S --noconfirm --noprogressbar --needed xorg-server-xvfb gnome-keyring procps-ng; }
else
    fail "this image has neither dnf nor pacman"
fi

# Before the test's own packages add libraries the app's package should have
# asked for.
step "Every library is there"
for program in /usr/bin/assimilate-{desktop,server,agent} "$APP"/postgres/bin/*; do
    if ldd "$program" | grep 'not found'; then fail "$program misses a library"; fi
done
# borg reaches remote repositories through ssh.
command -v ssh >/dev/null || fail "the package does not bring ssh"
"$APP/borg/borg.exe" --version

step "Install the tools of this test"
install_tools

step "The installed server, agent and PostgreSQL bring the stack up"
for test in desktop_runtime embedded_postgres; do
    as_tester ASSIMILATE_TEST_SERVER_BIN=/usr/bin/assimilate-server \
        ASSIMILATE_TEST_AGENT_BIN=/usr/bin/assimilate-agent \
        ASSIMILATE_TEST_PG_INSTALL_DIR="$APP/postgres" \
        "/smoke/tests/$test" --ignored --test-threads=1
done

step "The app starts with a window and a keychain"
as_tester ASSIMILATE_DESKTOP_DATA_DIR="$DATA" \
    xvfb-run -a /smoke/scripts/with-unlocked-keyring.sh assimilate-desktop >/home/tester/app.log 2>&1 &
XVFB_RUN=$!
for _ in $(seq 120); do
    if grep -qs 'agent connected' "$LOGS/server.log"; then break; fi
    if grep -s ERROR "$LOGS/desktop.log"; then fail "the app reported an error"; fi
    kill -0 "$XVFB_RUN" 2>/dev/null || fail "the app exited"
    sleep 1
done
grep -qs 'agent connected' "$LOGS/server.log" || fail "the app's agent did not connect"
# It signs the window in after that, and says so if it can't.
sleep 5
pgrep -u tester -x assimilate-desk >/dev/null || fail "the app did not keep running"
pgrep -u tester -f WebKitWebProcess >/dev/null || fail "the window shows no page"
if grep ERROR "$LOGS/desktop.log"; then fail "the app reported an error"; fi
