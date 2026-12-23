// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");

// The label sync has tests of its own and needs far more of the API than this
// gate does, so it is replaced; everything it exports stays real.
const syncPath = require.resolve("../sync-pr-labels");
const realSync = require(syncPath);
require.cache[syncPath].exports = Object.assign(async () => {}, realSync);
const check = require("../pre-review-checks");

const HEAD = "abc123";
const passed = { id: 1, name: "CI job", status: "completed", conclusion: "success" };
const failed = { ...passed, conclusion: "failure" };

async function runClaude({ ci, checks = [passed], labels = [], force = false }) {
  const outputs = {};
  let checksRead = 0;
  const github = {
    paginate: async () => {
      checksRead += 1;
      return checks;
    },
    rest: {
      checks: { listForRef: () => {} },
      pulls: { get: async () => ({ data: { labels: labels.map((name) => ({ name })) } }) },
      actions: {
        listWorkflowRuns: async ({ head_sha }) => {
          assert.equal(head_sha, HEAD);
          return { data: { workflow_runs: ci } };
        },
      },
    },
  };
  await check({
    github,
    context: { repo: { owner: "o", repo: "r" } },
    core: {
      info: () => {},
      warning: () => {},
      setOutput: (name, value) => {
        outputs[name] = value;
      },
    },
    prNumber: 7,
    headSha: HEAD,
    force,
  });
  return { run: outputs.run_claude, checksRead };
}

const run = (conclusion, created_at = "2026-01-01T00:00:00Z") => ({ conclusion, created_at });

test("stops without waiting for checks while CI is unfinished", async () => {
  assert.deepEqual(await runClaude({ ci: [run(null)] }), { run: "false", checksRead: 0 });
  assert.deepEqual(await runClaude({ ci: [] }), { run: "false", checksRead: 0 });
});

test("a newer unfinished CI run counts, not the finished one before it", async () => {
  const ci = [run("success"), run(null, "2026-01-02T00:00:00Z")];
  assert.deepEqual(await runClaude({ ci }), { run: "false", checksRead: 0 });
});

test("a review asked for by hand goes on to wait for the checks", async () => {
  assert.deepEqual(await runClaude({ ci: [run(null)], force: true }), { run: "true", checksRead: 1 });
});

test("runs once CI and the other checks have passed", async () => {
  assert.deepEqual(await runClaude({ ci: [run("success")] }), { run: "true", checksRead: 1 });
});

test("does not run when another check failed", async () => {
  assert.equal((await runClaude({ ci: [run("success")], checks: [failed] })).run, "false");
});

test("does not run for a commit that has a verdict", async () => {
  const labels = [realSync.REVIEW_VERDICT_LABELS.APPROVED.name];
  assert.deepEqual(await runClaude({ ci: [run("success")], labels }), { run: "false", checksRead: 0 });
});
