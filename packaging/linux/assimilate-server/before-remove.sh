#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called before the package is removed, never for an upgrade.
set -e

if [ -d /run/systemd/system ]; then
    systemctl disable --now assimilate-server.service || true
elif command -v systemctl >/dev/null; then
    systemctl disable assimilate-server.service || true
fi
