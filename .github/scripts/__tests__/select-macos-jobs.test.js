// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { MAX_LISTED_FILES } = require("../lib/changed-files");
const { selectMacosJobs, main, LABEL } = require("../select-macos-jobs");

const NONE = { "macos-agent": false, "macos-desktop": false };
const ALL = { "macos-agent": true, "macos-desktop": true };
const AGENT = { ...NONE, "macos-agent": true };
const DESKTOP = { ...NONE, "macos-desktop": true };

const changed = (filename, patch = "@@ -1 +1 @@\n-let a = 1;\n+let a = 2;") => [
  { filename, patch },
];

test("shared code, dependencies and the CI workflow start no macOS job", () => {
  for (const file of [
    "Cargo.lock",
    "Cargo.toml",
    "docs/desktop.md",
    ".github/workflows/ci.yml",
    "crates/agent/src/main.rs",
    "crates/shared/src/lib.rs",
    "crates/desktop-core/src/runtime.rs",
    "desktop/src/main.rs",
  ]) {
    assert.deepEqual(selectMacosJobs(changed(file)), NONE, file);
  }
  assert.deepEqual(selectMacosJobs([]), NONE);
});

test("the packaging of the macOS agent starts its job", () => {
  for (const file of [
    ".github/workflows/build-agent.yml",
    ".github/actions/setup-agent-package-build/action.yml",
    "crates/agent/src/launchd.rs",
    "crates/agent/src/launchd_plist.rs",
    "crates/agent/src/service_config.rs",
  ]) {
    assert.deepEqual(selectMacosJobs(changed(file)), AGENT, file);
  }
});

test("the packaging of the desktop app starts its installers", () => {
  for (const file of [
    ".github/workflows/build-desktop.yml",
    "desktop/tauri.conf.json",
    "desktop/tauri.bundle.conf.json",
    "desktop/icons/icon.icns",
  ]) {
    assert.deepEqual(selectMacosJobs(changed(file)), DESKTOP, file);
  }
});

test("what bundles borg starts every macOS job", () => {
  assert.deepEqual(selectMacosJobs(changed("desktop/bundle.toml")), ALL);
  assert.deepEqual(selectMacosJobs(changed("scripts/desktop_bundle.py")), ALL);
});

test("a change to code for macOS counts, elsewhere it does not", () => {
  const patch = '@@ -1 +1,2 @@\n+#[cfg(target_os = "macos")]\n fn f() {}';
  assert.deepEqual(selectMacosJobs(changed("crates/agent/src/main.rs", patch)), AGENT);
  assert.deepEqual(selectMacosJobs(changed("crates/shared/Cargo.toml", patch)), AGENT);
  assert.deepEqual(selectMacosJobs(changed("desktop/src/app.rs", patch)), DESKTOP);
  assert.deepEqual(selectMacosJobs(changed("crates/desktop-core/src/paths.rs", patch)), DESKTOP);
  assert.deepEqual(selectMacosJobs(changed("docs/agents.md", patch)), NONE);
});

test("a file GitHub shows no patch for is judged by its name", () => {
  assert.deepEqual(selectMacosJobs([{ filename: "crates/agent/src/main.rs" }]), NONE);
  assert.deepEqual(selectMacosJobs([{ filename: "crates/agent/src/launchd.rs" }]), AGENT);
});

test("a moved file counts at its old place", () => {
  const moved = { filename: "docs/old.txt", previous_filename: "crates/agent/src/launchd.rs" };
  assert.deepEqual(selectMacosJobs([moved]), AGENT);
});

async function outputs({ eventName = "pull_request", files = [], labels = [] } = {}) {
  const set = {};
  const asked = [];
  await main({
    github: {
      paginate: async (_fn, params) => {
        asked.push(params);
        return files;
      },
      rest: {
        pulls: {
          listFiles: () => {},
          get: async (params) => {
            asked.push(params);
            return { data: { labels: labels.map((name) => ({ name })) } };
          },
        },
      },
    },
    context: {
      eventName,
      repo: { owner: "o", repo: "r" },
      payload: { pull_request: { number: 7, labels: [] } },
    },
    core: {
      info: () => {},
      setOutput: (name, value) => {
        set[name] = value;
      },
    },
  });
  return { set, asked };
}

test("main selects from the files of the pull request", async () => {
  const { set, asked } = await outputs({ files: changed("Cargo.lock"), labels: ["bug"] });
  assert.deepEqual(set, NONE);
  assert.deepEqual(asked, [
    { owner: "o", repo: "r", pull_number: 7 },
    { owner: "o", repo: "r", pull_number: 7, per_page: 100 },
  ]);
  assert.deepEqual((await outputs({ files: changed("desktop/bundle.toml") })).set, ALL);
});

test("the label starts every macOS job", async () => {
  const { set } = await outputs({ files: changed("docs/a.md"), labels: ["bug", LABEL] });
  assert.deepEqual(set, ALL);
});

test("main starts every macOS job on main without asking GitHub", async () => {
  assert.deepEqual(await outputs({ eventName: "push" }), { set: ALL, asked: [] });
});

test("main starts every macOS job when the file list is cut off", async () => {
  const files = Array.from({ length: MAX_LISTED_FILES }, () => ({ filename: "docs/a.md" }));
  assert.deepEqual((await outputs({ files })).set, ALL);
});
