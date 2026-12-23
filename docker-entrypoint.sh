#!/bin/sh

# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
set -e

SSH_DIR="${SSH_KEY_DIR:-/app/ssh}"
SSH_KEY="$SSH_DIR/id_ed25519"
SSH_PUB="$SSH_KEY.pub"

# The user's home used to be /app. Files still mounted there are not read any
# more, so say so instead of ignoring them.
for name in .ssh .cache .config; do
    if [ -e "/app/$name" ]; then
        echo "==> WARNING: /app/$name is no longer used. Mount it at /var/lib/assimilate/$name instead." >&2
    fi
done

# Fix volume ownership (may be root-owned from previous versions)
chown -R assimilate:assimilate "$SSH_DIR"

# Generate key pair on first run
if [ ! -f "$SSH_KEY" ]; then
    gosu assimilate ssh-keygen -t ed25519 -f "$SSH_KEY" -N "" -C "assimilate-server"
    echo "==> Generated new SSH key pair in $SSH_DIR"
fi

echo "==> SSH public key:"
cat "$SSH_PUB"
echo ""

# Start ssh-agent and load the repository key, and only that one. The relay
# offers every key in this agent to every agent, so the server's admin key
# (id_ed25519_admin, for logging in to agent hosts) and maintenance key
# (id_ed25519_maintenance) must never be added here: the server generates and
# reads them itself.
#
# A killed container leaves the agent's socket behind, and ssh-agent refuses to
# bind to a path that exists. No agent can be running yet, so the socket is
# stale. Remove it as root: /tmp is sticky, and root may delete there whoever
# owns the file.
rm -f /tmp/ssh-agent.sock
# Not eval "$(...)" in one go: that hides a failure of ssh-agent from set -e.
if ! agent_env="$(gosu assimilate ssh-agent -a /tmp/ssh-agent.sock)"; then
    echo "==> ERROR: could not start ssh-agent on /tmp/ssh-agent.sock" >&2
    exit 1
fi
eval "$agent_env" > /dev/null
gosu assimilate ssh-add "$SSH_KEY"

export SSH_AUTH_SOCK=/tmp/ssh-agent.sock

exec gosu assimilate /app/server "$@"
