#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Runs contrib/proxmox/assimilate-lxc.sh up to a healthy server. The commands
# of Proxmox VE are stand-ins, made of links to this file: "pct" creates Docker
# containers that run Debian 13 with systemd. Everything inside the containers
# is real.
#
#   scripts/test-proxmox-lxc.sh dist
#
# "dist" holds the output of build-linux-packages.sh. DOCKER_RUN_ARGS adds
# options to "docker create".
set -euo pipefail

IMAGE=assimilate-proxmox-test
TEMPLATE=debian-13-standard_13.10-1_amd64.tar.zst

pct() {
    local command="$1" id="$2" name="$TEST_PREFIX-$2" run_args
    shift 2
    case "$command" in
        create)
            [ "$1" = "local:vztmpl/$TEMPLATE" ] || return 1
            # systemd needs its own cgroups and, in Docker, the privileges to
            # mount them.
            read -ra run_args <<<"${DOCKER_RUN_ARGS:-}"
            docker create --name "$name" --privileged --cgroupns private --tmpfs /run --tmpfs /tmp \
                -v "$TEST_WORK/releases:/releases:ro" "${run_args[@]}" "$IMAGE" /sbin/init >/dev/null
            ;;
        start) docker start "$name" >/dev/null ;;
        push) docker cp -q "$1" "$name:$2" ;;
        exec)
            [ "$1" = -- ] || return 1
            shift
            docker exec "$name" "$@"
            ;;
        *) echo "pct $command $id: not in the stand-in" >&2; return 1 ;;
    esac
}

case "$(basename "$0")" in
    pct | pveam | pvesh | pvesm)
        echo "$(basename "$0") $*" >>"$TEST_WORK/calls"
        case "$(basename "$0") $*" in
            "pct "*) pct "$@" ;;
            "pvesh get /cluster/nextid") echo 100 ;;
            "pvesm status --content rootdir")
                echo "Name         Type     Status           Total            Used       Available        %"
                echo "broken     lvmthin   inactive               0               0               0    0.00%"
                echo "local-lvm  lvmthin     active       148086784        23456789       124629995   15.84%"
                ;;
            "pvesm status --content vztmpl")
                echo "Name         Type     Status           Total            Used       Available        %"
                echo "local         dir     active        98497780         8123456        85324776    8.25%"
                ;;
            "pveam update") echo "update successful" ;;
            "pveam available --section system")
                echo "system          debian-12-standard_12.12-1_amd64.tar.zst"
                echo "system          debian-13-standard_13.9-1_amd64.tar.zst"
                echo "system          $TEMPLATE"
                echo "system          ${TEMPLATE/amd64/arm64}"
                echo "system          ubuntu-26.04-standard_26.04-1_amd64.tar.zst"
                ;;
            "pveam download local $TEMPLATE") ;;
            *) echo "not in the stand-in: $*" >&2; exit 1 ;;
        esac
        exit
        ;;
esac

DIST="$(realpath "${1:?usage: $0 <packages>}")"
SCRIPT="$(realpath "$(dirname "$0")/../contrib/proxmox/assimilate-lxc.sh")"
TEST_WORK="$(mktemp -d)"
TEST_PREFIX="assimilate-proxmox-$$"
export TEST_WORK TEST_PREFIX

fail() {
    trap - ERR
    echo "FAIL: $*" >&2
    cat "$TEST_WORK/output" >&2 || true
    exit 1
}
cleanup() {
    docker rm -f "$TEST_PREFIX-100" "$TEST_PREFIX-101" >/dev/null 2>&1 || true
    rm -rf "$TEST_WORK"
}
set -E
trap 'fail "line $LINENO"' ERR
trap cleanup EXIT
step() { echo "==> $*"; }
refuses() {
    # refuses MESSAGE COMMAND...
    local message="$1"
    shift
    if "$@" >"$TEST_WORK/output" 2>&1; then fail "expected a failure: $message"; fi
    grep -qF -- "$message" "$TEST_WORK/output" || fail "the script does not say: $message"
}
called() { grep -qxF -- "$1" "$TEST_WORK/calls" || fail "not called: $1, but: $(cat "$TEST_WORK/calls")"; }
in_container() {
    # in_container ID COMMAND...
    docker exec "$TEST_PREFIX-$1" "${@:2}"
}

step "Wrong options change nothing"
refuses "run this as root on a Proxmox VE host" bash "$SCRIPT"
mkdir "$TEST_WORK/bin"
for tool in pct pveam pvesh pvesm; do ln -s "$(realpath "$0")" "$TEST_WORK/bin/$tool"; done
export PATH="$TEST_WORK/bin:$PATH"
refuses "unknown option: --nonsense" bash "$SCRIPT" --nonsense 1
refuses "missing value: --id" bash "$SCRIPT" --id
refuses "not a release: ../main" bash "$SCRIPT" --release ../main
refuses "--gateway needs --ip" bash "$SCRIPT" --gateway 192.0.2.1
refuses "--ip needs the size of the network" bash "$SCRIPT" --ip 192.0.2.10
refuses "no such file: /missing.deb" bash "$SCRIPT" --deb /missing.deb
refuses "save the script to a file" bash -s <"$SCRIPT"
[ ! -e "$TEST_WORK/calls" ] || fail "called: $(cat "$TEST_WORK/calls")"

# Another builder, such as the one docker/setup-buildx-action adds, would keep
# the image to itself.
docker build --builder default --network host -t "$IMAGE" - <<'DOCKERFILE'
FROM debian:13
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd-sysv procps && rm -rf /var/lib/apt/lists/*
DOCKERFILE

# The releases page: "latest" is as published, v0.0.1 was tampered with and
# v0.0.2 has no packages.
RELEASES="$TEST_WORK/releases"
mkdir -p "$RELEASES/latest/download" "$RELEASES/download/v0.0.1" "$RELEASES/download/v0.0.2"
cp "$DIST"/*.deb "$DIST"/*.rpm "$RELEASES/latest/download/"
(cd "$RELEASES/latest/download" && sha256sum -- * >"$TEST_WORK/SHA256SUMS" && mv "$TEST_WORK/SHA256SUMS" .)
cp "$RELEASES/latest/download/"{assimilate-server-*.deb,SHA256SUMS} "$RELEASES/download/v0.0.1/"
for package in "$RELEASES/download/v0.0.1/"*.deb; do echo tampered >>"$package"; done
grep -v server "$RELEASES/latest/download/SHA256SUMS" >"$RELEASES/download/v0.0.2/SHA256SUMS"
chmod -R a+rX "$TEST_WORK"

check_server() {
    # check_server ID: $TEST_WORK/output is what the installation printed.
    local id="$1" url password secret database_password
    url="$(sed -n 's/^  URL: *//p' "$TEST_WORK/output")"
    password="$(sed -n 's/^  Password: *//p' "$TEST_WORK/output")"
    [ "${#password}" -eq 24 ] || fail "no password was printed"
    curl -fsS "$url/api/health" >/dev/null || fail "$url is not healthy"

    # The cookie has to work over plain http, as in a browser.
    curl -fsS -c "$TEST_WORK/cookies" "$url/api/auth/login" -H 'Content-Type: application/json' \
        -d "{\"username\":\"admin\",\"password\":\"$password\"}" >/dev/null || fail "the printed password is wrong"
    curl -fsS -b "$TEST_WORK/cookies" "$url/api/agents" >/dev/null || fail "the login does not last"
    if curl -fsS "$url/api/auth/login" -H 'Content-Type: application/json' \
        -d '{"username":"admin","password":"admin"}' >/dev/null 2>&1; then fail "admin/admin works"; fi

    [ "$(in_container "$id" stat -c '%a %U' /etc/assimilate/server.env)" = "600 root" ] || fail "server.env is not private"
    in_container "$id" cat /etc/assimilate/server.env >"$TEST_WORK/server.env"
    secret="$(sed -n 's/^ASSIMILATE_SECRET_KEY=//p' "$TEST_WORK/server.env")"
    database_password="$(sed -n 's|^DATABASE_URL=postgres://assimilate-server:\(.*\)@.*|\1|p' "$TEST_WORK/server.env")"
    [[ "$secret" =~ ^[0-9a-f]{64}$ ]] || fail "the secret key is not 32 random bytes"
    [[ "$database_password" =~ ^[0-9a-f]{64}$ ]] || fail "the database password is not 32 random bytes"
    { cat "$TEST_WORK/calls" "$TEST_WORK/output"; in_container "$id" sh -c 'ps -eo args; journalctl --no-pager; cat /var/log/postgresql/*'; } >"$TEST_WORK/public"
    if grep -qF -e "$secret" -e "$database_password" "$TEST_WORK/public"; then fail "a secret is in a log, the output or the process list"; fi
    grep -v '^  Password: ' "$TEST_WORK/public" >"$TEST_WORK/logs"
    if grep -qF "$password" "$TEST_WORK/server.env" "$TEST_WORK/logs"; then fail "the admin password was kept"; fi

    [ "$(in_container "$id" runuser -u postgres -- psql -qtAXc 'SHOW server_encoding' assimilate)" = UTF8 ] || fail "the database is not UTF-8"
}

step "A download that does not match SHA256SUMS is not installed"
refuses "does not match SHA256SUMS; nothing was installed" bash "$SCRIPT" --releases-url file:///releases --release v0.0.1
grep -qF 'pct destroy 100 --force' "$TEST_WORK/output" || fail "the script does not say how to clean up"
if in_container 100 test -e /usr/lib/assimilate-server; then fail "the package was installed"; fi
called "pveam download local $TEMPLATE"
called "pct create 100 local:vztmpl/$TEMPLATE --hostname assimilate --ostype debian --unprivileged 1 --features nesting=1 --cores 2 --memory 1024 --swap 512 --rootfs local-lvm:8 --net0 name=eth0,bridge=vmbr0,ip=dhcp --onboot 1"

install_in_100() { in_container 100 bash /root/assimilate-lxc.sh --install --releases-url file:///releases "$@"; }
refuses "has no server package" install_in_100 --release v0.0.2
refuses "use --release nightly" install_in_100 --release v0.0.3

step "Without Proxmox, the package of the latest release is downloaded and set up"
install_in_100 --release latest >"$TEST_WORK/output" 2>&1
check_server 100
in_container 100 sha256sum /etc/assimilate/server.env >"$TEST_WORK/before"
refuses "already set up" install_in_100
in_container 100 sha256sum /etc/assimilate/server.env | cmp - "$TEST_WORK/before" || fail "a second run changed the settings"

step "On Proxmox, a container is created and a local package set up in it"
bash "$SCRIPT" --deb "$(echo "$DIST"/assimilate-server-*.deb)" --id 101 --hostname backup --storage tank \
    --template-storage local --disk 20 --memory 2048 --cores 4 --bridge vmbr1 \
    --ip 192.0.2.10/24 --gateway 192.0.2.1 >"$TEST_WORK/output" 2>&1
called "pct create 101 local:vztmpl/$TEMPLATE --hostname backup --ostype debian --unprivileged 1 --features nesting=1 --cores 4 --memory 2048 --swap 512 --rootfs tank:20 --net0 name=eth0,bridge=vmbr1,ip=192.0.2.10/24,gw=192.0.2.1 --onboot 1"
check_server 101
[ -z "$(in_container 101 find /root -name 'assimilate*')" ] || fail "files were left in /root"

step "The server is back after a reboot of the container"
docker restart "$TEST_PREFIX-101" >/dev/null
for _ in $(seq 60); do
    if in_container 101 curl -fs -o /dev/null http://127.0.0.1:8080/api/health; then
        echo "PASS"
        exit 0
    fi
    sleep 1
done
fail "the server did not come back"
