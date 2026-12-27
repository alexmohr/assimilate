#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Runs the borg command lines of the agent and the server against a real borg
# 1.4, and what the version layer knows about borg 2 against a real borg 2. The
# tests are ignored otherwise, so this also fails when one of the modules that
# hold them did not run. See docs/contributing/development.md.
set -euo pipefail

: "${ASSIMILATE_TEST_BORG:?has to name a borg 1.4 executable}"
: "${ASSIMILATE_TEST_BORG2:?has to name a borg 2 executable}"
: "${DATABASE_URL:?has to name a PostgreSQL database}"

log=$(mktemp)
trap 'rm -f "$log"' EXIT

# One at a time: the server's tests share the process environment. The filter
# also matches a test's module, so it takes every test of the modules below,
# whatever its name.
cargo test --workspace --lib --bins real_borg -- --ignored --test-threads=1 --color=never | tee "$log"

for module in executor::tests::real_borg real_borg_tests borg::version::real_borg; do
  if ! grep -q "^test ${module}::.* ok$" "$log"; then
    echo "No test of ${module} ran." >&2
    exit 1
  fi
done
