// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..", "..", "..");
const read = (path) => readFileSync(join(ROOT, path), "utf-8");

/** The files a workflow for pull requests lists as the ones it depends on. */
function watched(workflow) {
  const [, list] = read(`.github/workflows/${workflow}`).match(/^ {4}paths: \[(.*)\]$/m);
  return list.split(", ");
}

test("the pages name the versions they are tested with", () => {
  const version = (script) => read(script).match(/^VERSION=([\d.]+)/m)?.[1];
  const proxmox = version("scripts/test-proxmox.sh");
  assert.ok(read("docs/proxmox.md").includes(`Tested on Proxmox VE ${proxmox}"`), proxmox);
  const unraid = version("scripts/test-unraid.sh");
  assert.ok(read("docs/unraid.md").includes(`Unraid ${unraid}`), unraid);
});

test("every file the workflows watch exists", () => {
  for (const workflow of ["linux-packages.yml", "unraid.yml"]) {
    for (const path of watched(workflow)) {
      assert.ok(existsSync(join(ROOT, path.replace(/\/\*\*$/, ""))), `${workflow}: ${path}`);
    }
  }
});

test("a change to a page, its files or its test starts the test", () => {
  const needed = {
    "linux-packages.yml": ["docs/proxmox.md", "contrib/proxmox/**", "scripts/proxmox/**"],
    "unraid.yml": ["docs/unraid.md", "contrib/unraid/**", "scripts/unraid/**"],
  };
  for (const [workflow, paths] of Object.entries(needed)) {
    const list = watched(workflow);
    for (const path of paths) assert.ok(list.includes(path), `${workflow}: ${path}`);
  }
});
