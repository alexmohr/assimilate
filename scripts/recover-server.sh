#!/bin/bash

# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

# Rebuilds a lost Assimilate server, in Docker Compose, from one of its server
# backups and the recovery kit. See docs/server-backup.md.
# Usage: ./scripts/recover-server.sh <recovery kit> [--repository NAME] [--archive NAME]

set -euo pipefail

fail() {
    echo "recover-server: $1" >&2
    exit 1
}

[ $# -ge 1 ] || fail "usage: $0 <recovery kit> [--repository NAME] [--archive NAME]"
[ -r "$1" ] || fail "cannot read the recovery kit $1"
KIT="$(realpath "$1")"
shift

cd "$(dirname "$0")/.."

# .env gets the server's secret key.
umask 077
touch .env
chmod 600 .env

if [ -z "${ASSIMILATE_RECOVERY_PASSPHRASE:-}" ]; then
    read -r -s -p "Passphrase of the recovery kit: " ASSIMILATE_RECOVERY_PASSPHRASE
    echo
fi
export ASSIMILATE_RECOVERY_PASSPHRASE

# The server's own commands, in a container that is removed afterwards. The
# passphrase goes in by name, so that its value is not in the process list.
server() {
    docker compose run --rm -T -e ASSIMILATE_RECOVERY_PASSPHRASE "$@"
}

if ! grep -q '^POSTGRES_PASSWORD=.' .env; then
    sed -i '/^POSTGRES_PASSWORD=/d' .env
    printf 'POSTGRES_PASSWORD=%s\n' "$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')" >>.env
fi

echo "==> Reading the secret key from the recovery kit"
# docker-compose.yml wants a value for the key before there is one.
SECRET="$(ASSIMILATE_SECRET_KEY=not-recovered-yet \
    server --no-deps --entrypoint /app/server server recovery-secret <"$KIT")"
case "$SECRET" in
    '') fail "the recovery kit gave no secret key" ;;
    *\'* | *\\* | *$'\n'*)
        fail "the secret key holds a quote, backslash or line break; put it into .env by hand" ;;
esac
LINE="ASSIMILATE_SECRET_KEY='$SECRET'"
if grep -q '^ASSIMILATE_SECRET_KEY=.' .env; then
    grep -qxF -e "$LINE" -e "ASSIMILATE_SECRET_KEY=$SECRET" .env ||
        fail ".env holds another ASSIMILATE_SECRET_KEY; remove it if no server uses it"
else
    sed -i '/^ASSIMILATE_SECRET_KEY=/d' .env
    printf '%s\n' "$LINE" >>.env
fi
unset ASSIMILATE_SECRET_KEY

echo "==> The new server's SSH key, until its old ones are back"
server --no-deps server --version </dev/null
echo
echo "Authorize the public key above on the repository host, for the user in the"
read -r -p "repository's address. Then press Enter to go on. "

echo "==> Recovering the database and the SSH keys"
server server recover "$@" <"$KIT"

echo "==> Starting the server"
docker compose up -d
echo "The server is back. Remove the key you just authorized: the old ones are in place again."
