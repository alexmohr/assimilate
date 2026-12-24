#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called before the package is removed, never for an upgrade.
set -e

# Leave an agent that a unit in /etc runs from elsewhere alone.
unit=/etc/systemd/system/assimilate-agent.service
if [ ! -f "$unit" ] || grep -q '^ExecStart=/usr/bin/assimilate-agent' "$unit"; then
    if [ -d /run/systemd/system ]; then
        systemctl disable --now assimilate-agent.service || true
    elif command -v systemctl >/dev/null; then
        systemctl disable assimilate-agent.service || true
    fi
fi

# The unchanged policy goes with the package: left behind, it would keep the
# server from deploying an agent of its own. A policy the admin wrote stays.
policy=/etc/assimilate/policy.toml
if [ -f "$policy" ] && [ "$(cat "$policy")" = "$(cat /usr/share/assimilate-agent/policy.toml)" ]; then
    rm -f "$policy"
fi
