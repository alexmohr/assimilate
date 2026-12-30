#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Keeps what the documentation says has to outlive the container in the
# dataset: the repositories, authorized_keys and the SSH host key.
set -eu
umask 077
mkdir -p /mnt/repos /mnt/home/.ssh /mnt/host-keys
[ -f /mnt/host-keys/ed25519 ] || ssh-keygen -q -t ed25519 -N '' -f /mnt/host-keys/ed25519
[ -f /mnt/home/.ssh/authorized_keys ] || cp /mnt/server-key.pub /mnt/home/.ssh/authorized_keys
chown borg:borg /mnt/repos
chown -R borg:borg /mnt/home
exec /usr/sbin/sshd -D -e -o HostKey=/mnt/host-keys/ed25519 -o PasswordAuthentication=no
