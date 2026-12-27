// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");

/**
 * The tests with a real borg are ignored unless they are asked for, so CI
 * would stay green if it stopped asking (#718). These checks keep it asking,
 * and keep the borg 2 it asks with pinned.
 */
const ROOT = join(__dirname, "..", "..", "..");
const SCRIPT = join(ROOT, "scripts", "test-real-borg.sh");
const PINS = join(ROOT, ".github", "actions", "setup-test-borg2");

const RAN = [
  "test executor::tests::real_borg::a ... ok",
  "test real_borg_tests::b ... ok",
  "test borg::version::real_borg::c ... ok",
];

/** Runs the script with a cargo that prints `lines` and exits with `status`. */
function runScript({ lines = RAN, status = 0, env = {} } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "real-borg-"));
  try {
    const output = lines.map((line) => `echo '${line}'`).join("\n");
    writeFileSync(join(dir, "cargo"), `#!/bin/sh\n${output}\nexit ${status}\n`, { mode: 0o755 });
    return spawnSync("bash", [SCRIPT], {
      encoding: "utf-8",
      env: {
        PATH: `${dir}:${process.env.PATH}`,
        ASSIMILATE_TEST_BORG: "borg1",
        ASSIMILATE_TEST_BORG2: "borg2",
        DATABASE_URL: "postgres://test",
        ...env,
      },
    });
  } finally {
    rmSync(dir, { recursive: true });
  }
}

/** The definition of a job of ci.yml. */
function job(name) {
  const workflow = readFileSync(join(ROOT, ".github", "workflows", "ci.yml"), "utf-8");
  const [, rest] = workflow.split(`\n  ${name}:\n`);
  assert.ok(rest, `no job ${name} in ci.yml`);
  return rest.split(/\n {2}[a-z-]+:\n/)[0];
}

test("the script passes when the tests of every module ran", () => {
  const result = runScript();
  assert.equal(result.status, 0, result.stderr);
});

test("the script fails when the tests of a module did not run", () => {
  for (const missing of RAN) {
    const result = runScript({ lines: RAN.filter((line) => line !== missing) });
    assert.equal(result.status, 1, missing);
    assert.match(result.stderr, /No test of .* ran/);
  }
});

test("the script fails when a test fails or a borg is not named", () => {
  assert.equal(runScript({ status: 101 }).status, 101);
  for (const name of ["ASSIMILATE_TEST_BORG", "ASSIMILATE_TEST_BORG2", "DATABASE_URL"]) {
    const result = runScript({ env: { [name]: "" } });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, new RegExp(name));
  }
});

test("CI runs the script with both versions of borg", () => {
  const rust = job("rust");
  const script = rust.indexOf("run: scripts/test-real-borg.sh\n");
  assert.notEqual(script, -1);
  for (const action of ["setup-test-borg", "setup-test-borg2"]) {
    const setup = rust.indexOf(`uses: ./.github/actions/${action}\n`);
    assert.ok(setup !== -1 && setup < script, action);
  }
});

test("a job that runs every ignored test sets up the borg it needs first", () => {
  const steps = [
    ["db-integration", "-p server --lib -- --ignored", ["setup-test-borg"]],
    ["coverage", "--include-ignored", ["setup-test-borg", "setup-test-borg2"]],
  ];
  for (const [name, command, actions] of steps) {
    const body = job(name);
    const run = body.indexOf(command);
    assert.notEqual(run, -1, name);
    for (const action of actions) {
      const setup = body.indexOf(`uses: ./.github/actions/${action}\n`);
      assert.ok(setup !== -1 && setup < run, `${name}: ${action}`);
    }
  }
});

test("borg 2 and what it is built with are pinned to a version and its hashes", () => {
  for (const [file, name] of [
    ["borg.txt", "borgbackup"],
    ["build.txt", "cython"],
  ]) {
    const pins = readFileSync(join(PINS, file), "utf-8")
      .replaceAll("\\\n", " ")
      .split("\n")
      .filter((line) => line.trim() !== "" && !line.trim().startsWith("#"));
    assert.ok(pins.some((pin) => pin.startsWith(`${name}==`)), file);
    for (const pin of pins) {
      assert.match(pin, /^[a-z0-9-]+==\S+ .*--hash=sha256:[0-9a-f]{64}/, file);
    }
  }
  const action = readFileSync(join(PINS, "action.yml"), "utf-8");
  const installs = action.split("\n").filter((line) => line.includes("/bin/pip"));
  assert.equal(installs.length, 2);
  for (const install of installs) {
    assert.match(install, / --require-hashes /);
  }
});
