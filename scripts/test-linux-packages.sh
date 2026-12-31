#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Installs the Linux packages in a container that runs systemd and checks what
# a user meets: nothing starts before it is configured, secrets stay private,
# the server and the agent work with each other, a host installed with
# install.sh can change over, an upgrade keeps the settings, and removing and
# purging leave what the docs say.
#
#   scripts/test-linux-packages.sh dist newer debian:13
#
# "dist" and "newer" hold the output of build-linux-packages.sh, "newer" of a
# higher version. DOCKER_RUN_ARGS adds options to "docker run".
set -euo pipefail

if [ "${1:-}" != --inside ]; then
    DIST="$(realpath "${1:?usage: $0 <packages> <newer packages> <image>}")"
    NEWER="$(realpath "${2:?usage: $0 <packages> <newer packages> <image>}")"
    IMAGE="${3:?usage: $0 <packages> <newer packages> <image>}"
    SCRIPT="$(realpath "$0")"

    TAG="assimilate-package-test:${IMAGE//[:\/]/-}"
    # Another builder, such as the one docker/setup-buildx-action adds, would
    # keep the image to itself.
    docker build --builder default --network host -t "$TAG" - <<DOCKERFILE
FROM $IMAGE
RUN if command -v dnf >/dev/null; then \\
        dnf install -y -q systemd postgresql-server openssh-server curl jq procps-ng findutils && postgresql-setup --initdb; \\
    else \\
        apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd-sysv postgresql openssh-server curl jq procps; \\
    fi
DOCKERFILE
    # systemd needs its own cgroups and, in a container, the privileges to
    # mount them.
    read -ra RUN_ARGS <<<"${DOCKER_RUN_ARGS:-}"
    CONTAINER="$(docker run -d --privileged --cgroupns private --tmpfs /run --tmpfs /tmp \
        -v "$DIST:/packages/dist:ro" -v "$NEWER:/packages/newer:ro" -v "$SCRIPT:/packages/test.sh:ro" \
        "${RUN_ARGS[@]}" "$TAG" /sbin/init)"
    trap 'docker rm -f "$CONTAINER" >/dev/null' EXIT
    docker exec "$CONTAINER" bash /packages/test.sh --inside
    echo "PASS: $IMAGE"
    exit 0
fi

SERVER=http://127.0.0.1:8080
UNITS=(assimilate-server.service assimilate-server-ssh-agent.service assimilate-agent.service)
WORK=/root/package-test
mkdir -p "$WORK"

fail() {
    echo "FAIL: $*" >&2
    journalctl --no-pager -n 60 "${UNITS[@]/#/--unit=}" >&2 || true
    exit 1
}
set -E
trap 'fail "line $LINENO"' ERR
step() { echo "==> $*"; }
wait_for() {
    # wait_for WHAT COMMAND...
    local what="$1"
    shift
    for _ in $(seq 60); do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    fail "gave up waiting for $what"
}

if command -v dnf >/dev/null; then
    FORMAT=rpm
    install_package() { dnf install -y -q /packages/"$1"/"$2"-*.rpm; }
    remove_package() { dnf remove -y -q "$1"; }
else
    FORMAT=deb
    install_package() { DEBIAN_FRONTEND=noninteractive apt-get install -y -qq /packages/"$1"/"$2"-*.deb </dev/null; }
    remove_package() { DEBIAN_FRONTEND=noninteractive apt-get purge -y -qq "$1"; }
fi

api() {
    # api METHOD PATH [JSON]
    if ! curl -sS --fail-with-body -b "$WORK/cookies" -c "$WORK/cookies" -X "$1" "$SERVER$2" \
        -H 'Content-Type: application/json' ${3:+-d "$3"} -o "$WORK/answer"; then
        cat "$WORK/answer" >&2
        return 1
    fi
    cat "$WORK/answer"
}
is_connected() {
    api GET /api/agents | jq -e --arg h "$(uname -n)" \
        'any(.[]; (.hostname | ascii_downcase) == ($h | ascii_downcase) and .is_connected)'
}
is_disconnected() { ! is_connected; }
pid_of() { systemctl show -P MainPID "$1"; }
program_of() { readlink "/proc/$(pid_of "$1")/exe"; }
assert_mode() {
    # assert_mode FILE "MODE OWNER"
    [ "$(stat -c '%a %U' "$1")" = "$2" ] || fail "$1 is $(stat -c '%a %U' "$1"), expected $2"
}
assert_idle() {
    [ "$(systemctl is-active "$1")" = inactive ] || fail "$1 was started by its package"
    [ "$(systemctl is-enabled "$1")" = disabled ] || fail "$1 was enabled by its package"
}
set_env() {
    # set_env FILE NAME VALUE; a "sed" with the value would show it in the process list.
    local line
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in "$2="*) printf '%s=%s\n' "$2" "$3" ;; *) printf '%s\n' "$line" ;; esac
    done <"$1" >"$WORK/env"
    cat "$WORK/env" >"$1"
}

wait_for systemd systemctl list-units
systemctl start postgresql

step "A new agent package is not started, and removing it leaves nothing"
install_package dist assimilate-agent 2>&1 | tee "$WORK/output"
grep -q 'Fill in /etc/assimilate/agent.env' "$WORK/output" || fail "the package does not say what to do next"
assert_idle assimilate-agent
assert_mode /etc/assimilate "755 root"
assert_mode /etc/assimilate/agent.env "600 root"
assert_mode /etc/assimilate/policy.toml "644 root"
assimilate-agent --version
borg --version
remove_package assimilate-agent
[ ! -e /etc/assimilate ] || fail "removing the unused package left $(ls -A /etc/assimilate)"

step "The server package is not started before it is configured"
install_package dist assimilate-server
assert_idle assimilate-server
assert_mode /etc/assimilate/server.env "600 root"

step "The configured server starts, as its own user"
runuser -u postgres -- createuser assimilate-server
runuser -u postgres -- createdb -O assimilate-server assimilate
SECRET="$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')"
set_env /etc/assimilate/server.env ASSIMILATE_SECRET_KEY "$SECRET"
assert_mode /etc/assimilate/server.env "600 root"
systemctl enable --now assimilate-server
wait_for "the server" curl -fsS "$SERVER/api/health"
[ "$(ps -o user:32= -p "$(pid_of assimilate-server)" | tr -d ' ')" = assimilate-server ] || fail "the server runs as another user"
assert_mode /var/lib/assimilate-server "700 assimilate-server"
for key in id_ed25519 id_ed25519_admin; do
    assert_mode "/var/lib/assimilate-server/ssh/$key" "600 assimilate-server"
done
for page in / /docs/; do
    curl -fsSL "$SERVER$page" >"$WORK/page.html"
    grep -qi '<html' "$WORK/page.html" || fail "the server does not serve $page"
done
# The relay offers every key in this agent to every backup agent.
holds_repository_key() {
    runuser -u assimilate-server -- env SSH_AUTH_SOCK=/run/assimilate-server-ssh-agent/agent.sock ssh-add -L >"$WORK/keys"
    [ "$(cut -d ' ' -f 3 "$WORK/keys")" = assimilate-server ]
}
no_repository_key() { ! holds_repository_key; }
holds_repository_key || fail "the SSH agent holds: $(cat "$WORK/keys")"
SERVER_BEFORE="$(pid_of assimilate-server)"
systemctl kill --signal=KILL assimilate-server-ssh-agent
wait_for "the killed SSH agent to go" no_repository_key
wait_for "the killed SSH agent to come back" holds_repository_key
[ "$(pid_of assimilate-server)" = "$SERVER_BEFORE" ] || fail "the server stopped with its SSH agent"
systemctl show assimilate-server >"$WORK/public"
ps -eo args >>"$WORK/public"
if grep -qF "$SECRET" "$WORK/public"; then fail "every user can read the secret key"; fi
if runuser -u nobody -- cat /etc/assimilate/server.env 2>/dev/null; then fail "every user can read server.env"; fi

step "A host installed with install.sh keeps its agent when the package arrives"
PASSWORD="package-test-password"
login() { api POST /api/auth/login "{\"username\":\"admin\",\"password\":\"$1\"}"; }
login admin >/dev/null
api POST /api/auth/change-password "{\"new_password\":\"$PASSWORD\"}" >/dev/null
login "$PASSWORD" >/dev/null
SERVER_KEY="$(api GET /api/system/agent-channel-key | jq -r .public_key)"
ENROLLMENT="$(api POST /api/enrollment-tokens '{"lifetime_secs":900}' | jq -r .plaintext)"
{ echo "BORG_ENROLLMENT_TOKEN=$ENROLLMENT"; curl -fsSL "$SERVER/install.sh"; } \
    | sh -s -- --server "$SERVER" --server-key "$SERVER_KEY"
wait_for "the agent of install.sh" is_connected
BEFORE="$(pid_of assimilate-agent)"
install_package dist assimilate-agent 2>&1 | tee "$WORK/output"
grep -q 'still runs the agent installed before' "$WORK/output" || fail "the package does not mention the other agent"
remove_package assimilate-agent
install_package dist assimilate-agent
[ "$(pid_of assimilate-agent)" = "$BEFORE" ] || fail "the package touched the agent of install.sh"

step "Changing over to the package, as docs/agents.md says"
TOKEN="$(sed -n 's/^BORG_AGENT_TOKEN=//p' /etc/assimilate-agent.env)"
set_env /etc/assimilate/agent.env BORG_SERVER_URL "$SERVER"
set_env /etc/assimilate/agent.env BORG_SERVER_KEY "$SERVER_KEY"
set_env /etc/assimilate/agent.env BORG_AGENT_TOKEN "$TOKEN"
systemctl disable --now assimilate-agent assimilate-agent-update.path
rm /etc/systemd/system/assimilate-agent.service /etc/systemd/system/assimilate-agent-update.* \
    /etc/assimilate-agent.env /usr/local/bin/assimilate-agent
systemctl daemon-reload
wait_for "the old agent to go" is_disconnected
systemctl enable --now assimilate-agent
wait_for "the packaged agent" is_connected
[ "$(program_of assimilate-agent)" = /usr/bin/assimilate-agent ] || fail "the service runs $(program_of assimilate-agent)"
systemctl show assimilate-agent >"$WORK/public"
ps -eo args >>"$WORK/public"
if grep -qF "$TOKEN" "$WORK/public"; then fail "every user can read the agent's token"; fi

step "The server leaves updates of the packaged agent to the package manager"
AGENT="$(api GET /api/agents | jq -r '.[0].hostname')"
api GET "/api/agents/$AGENT" >"$WORK/agent.json"
jq -e '[.. | .self_update? // empty] | index("disabled_by_host")' "$WORK/agent.json" >/dev/null \
    || fail "the server believes it can update the agent: $(cat "$WORK/agent.json")"
curl -sS -b "$WORK/cookies" -X POST "$SERVER/api/agents/$AGENT/deploy" -H 'Content-Type: application/json' \
    -d "{\"ssh_host\":\"127.0.0.1\",\"ssh_user\":\"root\",\"server_url\":\"$SERVER\"}" >"$WORK/deploy.json"
grep -q ssh_deploy "$WORK/deploy.json" || fail "a deploy over SSH was not refused: $(cat "$WORK/deploy.json")"

step "The server can restart the packaged agent"
BEFORE="$(pid_of assimilate-agent)"
api POST "/api/agents/$AGENT/restart" >/dev/null
restarted() { [ "$(pid_of assimilate-agent)" != "$BEFORE" ] && [ "$(pid_of assimilate-agent)" != 0 ]; }
wait_for "the restart" restarted
wait_for "the restarted agent" is_connected

step "The packaged agent backs up to a repository the packaged server created"
# An SSH server of the test's own, on its own port, as the repository host.
ssh-keygen -q -t ed25519 -N "" -f "$WORK/host_key"
mkdir -p /run/sshd /root/.ssh /srv/borg
# Fedora locks root, and sshd without PAM refuses a locked user.
usermod -p "*" root
cp /var/lib/assimilate-server/ssh/id_ed25519.pub /root/.ssh/authorized_keys
"$(command -v sshd)" -p 2222 -h "$WORK/host_key" -o PidFile=none -o UsePAM=no
api POST /api/ssh/host-keys/scan '{"ssh_host":"127.0.0.1","ssh_port":2222}' >"$WORK/scan.json"
api POST /api/ssh/host-keys "$(jq -c '{ssh_host, ssh_port, host_key}' "$WORK/scan.json")" >/dev/null
REPO="$(api POST /api/repos/init '{"name":"test","repo_path":"/srv/borg/test","ssh_user":"root","ssh_host":"127.0.0.1","ssh_port":2222,"passphrase":"package-test-passphrase","encryption":"repokey-blake2"}' | jq .repo.id)"
SCHEDULE="$(api POST /api/schedules "{\"agent_ids\":[$(jq .id "$WORK/agent.json")],\"repo_id\":$REPO,\"cron_expression\":\"0 2 1 1 *\",\"enabled\":true,\"backup_sources\":[\"/etc\"]}" | jq .id)"
api POST "/api/schedules/$SCHEDULE/run" "{}" >/dev/null
backed_up() {
    api GET "/api/schedules/$SCHEDULE/reports" >"$WORK/reports.json"
    jq -e '[.. | .status? // empty] | index("success")' "$WORK/reports.json"
}
wait_for "the backup" backed_up

step "An upgrade keeps the settings and runs the new version"
echo '# an edit by the admin' >>/etc/assimilate/policy.toml
sha256sum /etc/assimilate/* /var/lib/assimilate-server/ssh/id_ed25519* >"$WORK/settings"
BEFORE="$(pid_of assimilate-agent)"
SERVER_BEFORE="$(pid_of assimilate-server)"
install_package newer assimilate-server
install_package newer assimilate-agent
sha256sum --quiet -c "$WORK/settings" || fail "the upgrade changed the settings"
assert_mode /etc/assimilate/agent.env "600 root"
assert_mode /etc/assimilate/server.env "600 root"
wait_for "the upgraded server" curl -fsS "$SERVER/api/health"
restarted || fail "the old agent still runs"
[ "$(pid_of assimilate-server)" != "$SERVER_BEFORE" ] || fail "the old server still runs"
login "$PASSWORD" >/dev/null
wait_for "the upgraded agent" is_connected

step "Removing the packages stops the services and keeps what the docs say"
if [ "$FORMAT" = deb ]; then
    # Only a purge deletes the settings and the keys.
    DEBIAN_FRONTEND=noninteractive apt-get remove -y -qq assimilate-agent assimilate-server
    [ ! -e /usr/bin/assimilate-agent ] && [ ! -e /usr/lib/assimilate-server ] || fail "a removal left the programs"
    sha256sum --quiet -c "$WORK/settings" || fail "a removal without a purge changed the settings"
    assert_mode /etc/assimilate/agent.env "600 root"
    assert_mode /etc/assimilate/server.env "600 root"
fi
remove_package assimilate-agent
remove_package assimilate-server
systemctl daemon-reload
for unit in "${UNITS[@]}"; do
    [ "$(systemctl is-active "$unit")" = inactive ] || fail "$unit is $(systemctl is-active "$unit") after its removal"
    [ ! -e "/etc/systemd/system/multi-user.target.wants/$unit" ] || fail "$unit is still enabled"
done
[ -e /etc/assimilate/policy.toml ] || [ -e /etc/assimilate/policy.toml.rpmsave ] || fail "the edited policy is gone"
if [ "$FORMAT" = rpm ]; then
    assert_mode /etc/assimilate/agent.env.rpmsave "600 root"
    assert_mode /etc/assimilate/server.env.rpmsave "600 root"
    [ -e /var/lib/assimilate-server/ssh/id_ed25519 ] || fail "the SSH key is gone"
else
    [ ! -e /etc/assimilate/agent.env ] && [ ! -e /etc/assimilate/server.env ] || fail "a purge left the secrets"
    [ ! -e /var/lib/assimilate-server ] || fail "a purge left the server's files"
fi
runuser -u postgres -- psql -qtAc 'SELECT count(*) FROM agents' assimilate | grep -qx 1 || fail "the database was touched"
