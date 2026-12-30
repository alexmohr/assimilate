#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Installs Proxmox VE in a virtual machine and follows docs/proxmox.md on it,
# with the script and the Linux packages of this checkout:
#
#   scripts/test-proxmox.sh <packages> [directory]
#
# "packages" holds the output of build-linux-packages.sh. The directory keeps
# the ISO, the installed system and the logs of its console. Needs QEMU,
# xorriso, an SSH client, Node.js 22, 6 GB of memory and 20 GB of disk space,
# and /dev/kvm to be done in minutes instead of hours. See
# docs/contributing/development.md.
#
# scripts/test-proxmox-lxc.sh tests the options and the errors of the script,
# without Proxmox VE.
set -euo pipefail

# The release the page is tested with. The digest is the one Proxmox publishes
# next to the ISO.
VERSION=9.3-1
SHA256=cc4fc97b9ac3a5712ad5b665195753571923a18e11f5c2ebb113fdc29a50bd36
URL="https://enterprise.proxmox.com/iso/proxmox-ve_$VERSION.iso"

PACKAGES="$(realpath "${1:?usage: $0 <packages> [directory]}")"
DIRECTORY="${2:-$(mktemp -d)}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

mkdir -p "$DIRECTORY"
ISO="$DIRECTORY/proxmox-ve_$VERSION.iso"
if ! echo "$SHA256  $ISO" | sha256sum --check --status 2>/dev/null; then
    curl --fail --silent --show-error --location --retry 5 --retry-all-errors --output "$ISO" "$URL"
    echo "$SHA256  $ISO" | sha256sum --check
fi

PROXMOX_TEST_ISO="$ISO" PROXMOX_TEST_DIRECTORY="$DIRECTORY/machine" PROXMOX_TEST_PACKAGES="$PACKAGES" \
    node --test --test-reporter=spec "$ROOT/scripts/proxmox/proxmox.test.js"
