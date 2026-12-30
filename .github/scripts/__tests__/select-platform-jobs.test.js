// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { selectJobs, main, MAX_LISTED_FILES } = require("../select-platform-jobs");

const NONE = { agent: false, windows: false, desktop: false };
const ALL = { agent: true, windows: true, desktop: true };

test("docs and frontend changes need no platform job", () => {
  assert.deepEqual(
    selectJobs(["docs/agents.md", "frontend/src/App.vue", ".github/workflows/pages.yml"]),
    NONE,
  );
  assert.deepEqual(selectJobs([]), NONE);
});

test("server code needs only the Windows checks, which lint it", () => {
  assert.deepEqual(selectJobs(["crates/server/src/main.rs"]), { ...NONE, windows: true });
  assert.deepEqual(selectJobs([".sqlx/query-1.json"]), { ...NONE, windows: true });
});

test("the test of the Windows install script runs in the Windows checks", () => {
  assert.deepEqual(selectJobs(["scripts/test-install-ps1.ps1"]), { ...NONE, windows: true });
});

test("agent and shared code need the agent jobs and the Windows checks", () => {
  const expected = { agent: true, windows: true, desktop: false };
  assert.deepEqual(selectJobs(["crates/agent/src/main.rs"]), expected);
  assert.deepEqual(selectJobs(["crates/shared/src/lib.rs"]), expected);
  assert.deepEqual(selectJobs(["testdata/parity/hooks.json"]), expected);
});

test("the desktop app needs the installers", () => {
  assert.deepEqual(selectJobs(["desktop/src/main.rs"]), { ...NONE, desktop: true });
  assert.deepEqual(selectJobs(["scripts/build-libxml2.sh"]), { ...NONE, desktop: true });
  assert.deepEqual(selectJobs(["crates/desktop-core/src/lib.rs"]), {
    ...NONE,
    windows: true,
    desktop: true,
  });
});

test("the packages for other distributions are tested with the installers", () => {
  for (const file of [
    "packaging/arch/desktop.pkgbuild.in",
    "scripts/arch_pkgbuild.py",
    "scripts/test-desktop-package.sh",
    "scripts/with-unlocked-keyring.sh",
  ]) {
    assert.deepEqual(selectJobs([file]), { ...NONE, desktop: true }, file);
  }
  assert.deepEqual(selectJobs(["packaging/linux/assimilate-agent/agent.env"]), NONE);
});

test("the Flatpak and the container are tested with the installers", () => {
  for (const file of [
    "Dockerfile.desktop",
    "packaging/docker/run-desktop.sh",
    "packaging/flatpak/tray-libraries.txt",
    "scripts/build-flatpak.sh",
    "scripts/test-desktop-sandbox.sh",
  ]) {
    assert.deepEqual(selectJobs([file]), { ...NONE, desktop: true }, file);
  }
  assert.deepEqual(selectJobs(["Dockerfile.agent"]), NONE);
});

test("the bundled borg is in the agent packages and the installers", () => {
  const expected = { agent: true, windows: false, desktop: true };
  assert.deepEqual(selectJobs(["desktop/bundle.toml"]), expected);
  assert.deepEqual(selectJobs(["scripts/desktop_bundle.py"]), expected);
});

test("the notices of the binaries' crates are in the agent packages and the installers", () => {
  const expected = { agent: true, windows: false, desktop: true };
  assert.deepEqual(selectJobs(["scripts/rust_notices.py"]), expected);
  assert.deepEqual(selectJobs(["scripts/rust-license-texts.toml"]), expected);
});

test("the Windows agent's repository host is only used by the agent packages", () => {
  const expected = { ...NONE, agent: true };
  assert.deepEqual(selectJobs(["scripts/wsl-borg-host.sh"]), expected);
});

test("dependencies and the workflows need every job", () => {
  for (const file of [
    "Cargo.toml",
    "Cargo.lock",
    ".cargo/config.toml",
    ".github/workflows/ci.yml",
    ".github/workflows/build-agent.yml",
    ".github/workflows/build-desktop.yml",
    ".github/actions/crate-version/action.yml",
    ".github/scripts/select-platform-jobs.js",
  ]) {
    assert.deepEqual(selectJobs([file]), ALL, file);
  }
});

test("one file that matters among others is enough", () => {
  assert.deepEqual(selectJobs(["README.md", "Cargo.lock"]), ALL);
});

async function outputs(eventName, files) {
  const set = {};
  let requested = null;
  await main({
    github: {
      paginate: async (_fn, params) => {
        requested = params;
        return files;
      },
      rest: { pulls: { listFiles: () => {} } },
    },
    context: {
      eventName,
      repo: { owner: "o", repo: "r" },
      payload: { pull_request: { number: 7 } },
    },
    core: {
      info: () => {},
      setOutput: (name, value) => {
        set[name] = value;
      },
    },
  });
  return { set, requested };
}

test("main selects from the files of the pull request", async () => {
  const { set, requested } = await outputs("pull_request", [{ filename: "docs/agents.md" }]);
  assert.deepEqual(set, NONE);
  assert.deepEqual(requested, { owner: "o", repo: "r", pull_number: 7, per_page: 100 });
});

test("main counts a moved file at its old place", async () => {
  const moved = { filename: "docs/old.rs", previous_filename: "crates/agent/src/old.rs" };
  const { set } = await outputs("pull_request", [moved]);
  assert.equal(set.agent, true);
});

test("main runs everything on main without asking for files", async () => {
  const { set, requested } = await outputs("push", []);
  assert.deepEqual(set, ALL);
  assert.equal(requested, null);
});

test("main runs everything when the file list is cut off", async () => {
  const files = Array.from({ length: MAX_LISTED_FILES }, () => ({ filename: "docs/a.md" }));
  assert.deepEqual((await outputs("pull_request", files)).set, ALL);
});
