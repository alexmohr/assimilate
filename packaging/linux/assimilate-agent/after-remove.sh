#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called with "remove", or "purge" for "apt purge" only.
set -e
action="$1"

if [ "$action" = purge ]; then
    rm -f /etc/assimilate/agent.env
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
fi
