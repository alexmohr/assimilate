// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { existsSync } = require("node:fs");
const { join } = require("node:path");
const { MAX_LISTED_FILES } = require("../lib/changed-files.js");
const { main, needsTrueNas } = require("../select-truenas-job.js");
const { selectOutputs } = require("./support/select-outputs.js");

test("what the test on TrueNAS uses starts it", () => {
  for (const file of [
    ".github/actions/setup-vm-test/action.yml",
    ".github/actions/stage-agent-binaries/action.yml",
    ".github/scripts/select-truenas-job.js",
    ".github/workflows/ci.yml",
    "Dockerfile.agent",
    "Dockerfile.server",
    "contrib/truenas/assimilate.yaml",
    "crates/server/src/api/append_only.rs",
    "crates/server/src/api/append_only/snapshot.rs",
    "crates/server/src/maintenance.rs",
    "crates/server/src/ssh/append_only.rs",
    "crates/server/src/ssh/authorized_keys.rs",
    "crates/server/src/ssh/backup_key.rs",
    "crates/server/src/ssh/host_keys.rs",
    "crates/server/src/ssh/keys.rs",
    "crates/server/src/ssh/snapshot.rs",
    "crates/server/src/ssh/ssh2_keys.rs",
    "docker-entrypoint.sh",
    "docs/append-only.md",
    "docs/truenas.md",
    "frontend/src/components/RepoMaintenanceSnapshot.vue",
    "scripts/test-truenas.sh",
    "scripts/truenas/truenas.test.js",
  ]) {
    assert.ok(existsSync(join(__dirname, "..", "..", "..", file)), `${file} is gone`);
    assert.ok(needsTrueNas([file]), file);
  }
});

test("deploying an agent over SSH and unit tests do not", () => {
  for (const file of [
    "crates/server/src/ssh/admin.rs",
    "crates/server/src/ssh/updater.rs",
    "crates/server/src/ssh/snapshot_tests.rs",
    "crates/server/src/maintenance/undo/tests.rs",
  ]) {
    assert.ok(existsSync(join(__dirname, "..", "..", "..", file)), `${file} is gone`);
    assert.ok(!needsTrueNas([file]), file);
  }
});

test("other changes do not", () => {
  assert.ok(!needsTrueNas(["README.md", "docs/unraid.md", "crates/server/src/main.rs"]));
  assert.ok(!needsTrueNas([]));
});

const selected = async (eventName, files) =>
  (await selectOutputs(main, eventName, files)).set.truenas;

test("main decides from the files of a pull request, and always runs it otherwise", async () => {
  assert.equal(await selected("pull_request", [{ filename: "docs/agents.md" }]), false);
  assert.equal(await selected("pull_request", [{ filename: "docs/truenas.md" }]), true);
  const moved = { filename: "old.md", previous_filename: "docs/truenas.md" };
  assert.equal(await selected("pull_request", [moved]), true);
  assert.equal(await selected("push", []), true);
  const cutOff = Array.from({ length: MAX_LISTED_FILES }, () => ({ filename: "docs/a.md" }));
  assert.equal(await selected("pull_request", cutOff), true);
});
