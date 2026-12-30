// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..", "..", "..");
const { codeBlock, codeBlocks, filledIn } = require(join(ROOT, "scripts/truenas/docs.js"));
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

test("the page names the TrueNAS version it is tested with", () => {
  const version = read("scripts/test-truenas.sh").match(/^VERSION=(\S+)$/m)?.[1];
  assert.match(version, /^\d+\.\d+\.\d+/);
  assert.ok(read("docs/truenas.md").includes(`TrueNAS ${version}`), version);
});
