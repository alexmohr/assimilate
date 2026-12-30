#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Installs TrueNAS in a virtual machine and follows docs/truenas.md and the
# TrueNAS part of docs/append-only.md on it, with the images of the server and
# the agent that Docker has on this host:
#
#   scripts/test-truenas.sh <server-image> <agent-image> [directory]
#
# The directory keeps the ISO, the machine's disks and the logs of its console.
# Needs QEMU, Docker, Node.js 22, 8 GB of memory and 20 GB of disk space, and
# /dev/kvm to be done in minutes instead of hours. See
# docs/contributing/development.md.
set -euo pipefail

# The release the pages are tested with. The digest is the one TrueNAS
# publishes next to the ISO.
VERSION=25.10.10
SHA256=d168882edf1ff3485036c769bb28da4f6c21cfbd56e27fb8bf8d19dac580eb68
URL="https://download.truenas.com/TrueNAS-SCALE-Goldeye/$VERSION/TrueNAS-SCALE-$VERSION.iso"

SERVER_IMAGE="${1:?usage: $0 <server-image> <agent-image> [directory]}"
AGENT_IMAGE="${2:?usage: $0 <server-image> <agent-image> [directory]}"
DIRECTORY="${3:-$(mktemp -d)}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

mkdir -p "$DIRECTORY"
ISO="$DIRECTORY/truenas-$VERSION.iso"
if ! echo "$SHA256  $ISO" | sha256sum --check --status 2>/dev/null; then
    curl --fail --silent --show-error --location --retry 5 --retry-all-errors --output "$ISO" "$URL"
    echo "$SHA256  $ISO" | sha256sum --check
fi

docker tag "$SERVER_IMAGE" ghcr.io/alexmohr/assimilate:truenas-test
docker tag "$AGENT_IMAGE" ghcr.io/alexmohr/assimilate-agent:truenas-test
docker pull --quiet postgres:19
docker build --quiet --tag assimilate-test-repository-host \
    --build-arg AGENT_IMAGE="$AGENT_IMAGE" "$ROOT/scripts/truenas/repository-host"

TRUENAS_TEST_ISO="$ISO" TRUENAS_TEST_DIRECTORY="$DIRECTORY/machine" \
    node --test --test-reporter=spec "$ROOT/scripts/truenas/truenas.test.js"
