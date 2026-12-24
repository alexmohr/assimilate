#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called with "install" or "upgrade", by the .deb and the .rpm.
set -e
action="$1"

# Not "assimilate": that is the user the docs give a backup agent that does not
# run as root, and the two must not be able to reach each other's files.
if ! getent passwd assimilate-server >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/assimilate-server \
        --shell /usr/sbin/nologin assimilate-server
fi

# The admin edits it, so an upgrade never replaces it. The .rpm ships it as a
# configuration file; the .deb gets it here, because dpkg would ask about it
# whenever the template changes.
if [ ! -e /etc/assimilate/server.env ]; then
    install -m 0600 /usr/share/assimilate-server/server.env /etc/assimilate/server.env
fi

if [ "$action" = install ]; then
    echo "assimilate-server: Fill in /etc/assimilate/server.env, then run: systemctl enable --now assimilate-server"
fi

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
    if [ "$action" = upgrade ]; then
        systemctl try-restart assimilate-server.service || true
    fi
fi
