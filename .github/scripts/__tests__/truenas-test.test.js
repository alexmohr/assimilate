// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { delimiter, join } = require("node:path");

const ROOT = join(__dirname, "..", "..", "..");
const { codeBlock, codeBlocks, filledIn } = require(join(ROOT, "scripts/truenas/docs.js"));
const { TrueNas } = require(join(ROOT, "scripts/truenas/truenas.js"));
const { Vm } = require(join(ROOT, "scripts/truenas/vm.js"));
const { until } = require(join(ROOT, "scripts/truenas/wait.js"));

/**
 * The test on a real TrueNAS takes minutes and runs on few pull requests, so
 * these check what can go wrong with it without one.
 */
const read = (path) => readFileSync(join(ROOT, path), "utf-8");

test("code blocks lose the indentation of the list they are in", () => {
  const page = "```bash\na\n```\n\n1. Step\n\n    ```yaml\n    b:\n      c: d\n    ```\n";
  assert.deepEqual(codeBlocks(page), ["a\n", "b:\n  c: d\n"]);
});

test("a code block has to be the only one with its marker", () => {
  assert.match(codeBlock("docs/truenas.md", "include:"), /^include:\n {2}- path: /);
  assert.throws(() => codeBlock("docs/truenas.md", "no such command"), /has 0 code blocks/);
  assert.throws(() => codeBlock("docs/truenas.md", "compose.yaml"), /code blocks with/);
});

test("every placeholder is filled in, and has to exist", () => {
  assert.equal(filledIn("cd /mnt/<pool>/a", { "<pool>": "tank" }), "cd /mnt/tank/a");
  assert.throws(() => filledIn("cd /mnt/tank", { "<pool>": "tank" }), /no <pool>/);
  assert.throws(() => filledIn("ssh <the host>", {}), /<the host> is not filled in/);
  assert.equal(filledIn("cat > .env <<EOF\n", {}), "cat > .env <<EOF\n");
});

test("waiting returns the result, and says what never came and why", async () => {
  const answers = [undefined, "done"];
  const pause = { pause: 0 };
  assert.equal(await until("it is done", 5, () => answers.shift(), pause), "done");
  await assert.rejects(
    until("it answers", 0, () => Promise.reject(new Error("refused")), pause),
    (error) => /it answers/.test(error.message) && error.cause.message === "refused",
  );
});

/** A directory for a machine, with a `qemu-img` that writes down its options. */
function machineDirectory(t) {
  const directory = mkdtempSync(join(tmpdir(), "truenas-"));
  const path = process.env.PATH;
  t.after(() => {
    process.env.PATH = path;
    rmSync(directory, { recursive: true, force: true });
  });
  const program = (name, script) => {
    writeFileSync(join(directory, name), `#!/bin/sh\n${script}\n`);
    chmodSync(join(directory, name), 0o755);
  };
  // qemu-img create -q -f qcow2 <file> <options>
  program("qemu-img", 'shift 4; file=$1; shift; echo "$*" > "$file"');
  program("qemu-system-x86_64", "exit 0");
  process.env.PATH = `${directory}${delimiter}${path}`;
  return directory;
}

test("each run starts from the system as it was installed", async (t) => {
  const directory = machineDirectory(t);
  const vm = new Vm(directory);
  const disk = (name) => join(directory, `${name}.qcow2`);
  // What an installation that was interrupted leaves.
  writeFileSync(disk("boot"), "half installed");
  assert.equal(vm.isInstalled(), false);

  writeFileSync(disk("installed"), "installed");
  assert.equal(vm.isInstalled(), true);
  for (const run of ["first", "second"]) {
    vm.start();
    await vm.stopped(10);
    assert.equal(readFileSync(disk("boot"), "utf-8"), "-b installed.qcow2 -F qcow2\n", run);
    assert.equal(readFileSync(disk("data"), "utf-8"), "12G\n", run);
    assert.equal(readFileSync(disk("installed"), "utf-8"), "installed", run);
    // What the run leaves on its disks.
    writeFileSync(disk("boot"), "used");
    writeFileSync(disk("data"), "used");
  }
});

test("a second run in a directory lets the administrator in with the key of the first", async (t) => {
  const directory = machineDirectory(t);
  const keys = [];
  class Answering extends TrueNas {
    async call(method, ...params) {
      if (method === "user.update") keys.push(params[1].sshpubkey);
      return [{ id: 1 }];
    }
    async job() {}
  }
  await new Answering(directory).allowShell();
  await new Answering(directory).allowShell();
  assert.match(keys[0], /^ssh-ed25519 /);
  assert.equal(keys[1], keys[0]);
});

test("the page names the TrueNAS version it is tested with", () => {
  const version = read("scripts/test-truenas.sh").match(/^VERSION=(\S+)$/m)?.[1];
  assert.match(version, /^\d+\.\d+\.\d+/);
  assert.ok(read("docs/truenas.md").includes(`TrueNAS ${version}`), version);
});
