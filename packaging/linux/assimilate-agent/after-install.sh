#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Called with "install" or "upgrade", by the .deb and the .rpm.
set -e
action="$1"

# Files the admin edits, so an upgrade never replaces them. The .rpm ships them
# as configuration files; the .deb gets them here, because dpkg would ask about
# them whenever the template changes.
create() {
    [ -e "/etc/assimilate/$1" ] || install -m "$2" "/usr/share/assimilate-agent/$1" "/etc/assimilate/$1"
}
create agent.env 0600
create policy.toml 0644

# A unit in /etc, from install.sh or a deploy by the server, wins over the
# packaged one. If it starts another program, it is not this package's to touch.
unit=/etc/systemd/system/assimilate-agent.service
if [ -f "$unit" ] && ! grep -q '^ExecStart=/usr/bin/assimilate-agent' "$unit"; then
    overridden=yes
    echo "assimilate-agent: $unit still runs the agent installed before this package."
    echo "assimilate-agent: To change over, see 'Moving to the package' in the agent docs."
else
    overridden=no
    if [ "$action" = install ]; then
        echo "assimilate-agent: Fill in /etc/assimilate/agent.env, then run: systemctl enable --now assimilate-agent"
    fi
fi

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
    if [ "$action" = upgrade ] && [ "$overridden" = no ]; then
        systemctl try-restart assimilate-agent.service || true
    fi
fi
