#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Turns a fresh Ubuntu, imported into WSL on a Windows CI runner, into a borg
# repository host, and serves SSH on port 2222 until it is stopped. The Windows
# agent's relay test backs up to it: borg for Windows cannot serve a
# repository itself.
#
#   scripts/wsl-borg-host.sh <shared-dir>
#
# The folder is shared with Windows. The host leaves its addresses and its host
# key there, the latter last, and lets in the keys the test writes to
# authorized_keys in it.
set -euo pipefail

SHARED="${1:?usage: $0 <shared-dir>}"

export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends borgbackup openssh-server

useradd --create-home --shell /bin/bash borg
# Without a password, but not locked: sshd refuses a locked account.
usermod --password '*' borg

mkdir -p /run/sshd
hostname -I | tr ' ' '\n' > "$SHARED/addresses"
cp /etc/ssh/ssh_host_ed25519_key.pub "$SHARED/host_key.pub"
# A Windows drive has no Unix permissions for StrictModes to check.
exec /usr/sbin/sshd -D -e -p 2222 \
    -o PasswordAuthentication=no \
    -o StrictModes=no \
    -o "AuthorizedKeysFile=$SHARED/authorized_keys"
