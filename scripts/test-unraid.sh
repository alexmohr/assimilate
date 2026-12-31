#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Follows docs/unraid.md with the web interface of Unraid, on a Docker host in
# a container, and with the images of the server and the agent that Docker has
# on this host:
#
#   scripts/test-unraid.sh <server-image> <agent-image>
#
# Unraid itself needs a license bound to its boot device, so its system, and
# what it does when it boots, are not part of this. Needs Docker and Node.js
# 22. DOCKER_BUILD_ARGS adds options to "docker build". See
# docs/contributing/development.md.
set -euo pipefail

# The release whose web interface is used, and the commit of its tag.
VERSION=7.4.1
COMMIT=6ed056248a1ffa5d99f1bf4339aab43d50bddd68

SERVER_IMAGE="${1:?usage: $0 <server-image> <agent-image>}"
AGENT_IMAGE="${2:?usage: $0 <server-image> <agent-image>}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

echo "==> Unraid $VERSION"
read -ra build_args <<<"${DOCKER_BUILD_ARGS:-}"
build() { docker build --builder default --quiet "${build_args[@]}" "$@"; }
build --tag assimilate-test-unraid --build-arg WEBGUI_COMMIT="$COMMIT" "$ROOT/scripts/unraid"
build --tag assimilate-test-repository-host --build-arg AGENT_IMAGE="$AGENT_IMAGE" \
    "$ROOT/scripts/truenas/repository-host"

# The tag the templates name.
docker tag "$SERVER_IMAGE" ghcr.io/alexmohr/assimilate:latest
docker tag "$AGENT_IMAGE" ghcr.io/alexmohr/assimilate-agent:latest
docker image inspect postgres:19 >/dev/null 2>&1 || docker pull --quiet postgres:19

node --test --test-reporter=spec "$ROOT/scripts/unraid/unraid.test.js"
