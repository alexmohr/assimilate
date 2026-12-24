#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called with "remove", or "purge" for "apt purge" only. A purge also
# deletes the server's SSH keys and its secret, but never the database.
set -e
action="$1"

if [ "$action" = purge ]; then
    rm -f /etc/assimilate/server.env
    rm -rf /var/lib/assimilate-server
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
fi
