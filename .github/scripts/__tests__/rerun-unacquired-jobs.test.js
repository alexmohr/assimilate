// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { shouldRerun, isUnacquired, main, MAX_ATTEMPTS } = require("../rerun-unacquired-jobs");

const ok = { conclusion: "success", steps: [{}], runner_name: "r1" };
const skipped = { conclusion: "skipped", steps: [], runner_name: "" };
const unacquired = { conclusion: "cancelled", steps: [], runner_name: "" };
const failed = { conclusion: "failure", steps: [{}], runner_name: "r2" };
const cancelledMidRun = { conclusion: "cancelled", steps: [{}], runner_name: "r3" };

test("a job cancelled without steps or runner is unacquired", () => {
  assert.equal(isUnacquired(unacquired), true);
  assert.equal(isUnacquired({ conclusion: "cancelled" }), true);
  assert.equal(isUnacquired(cancelledMidRun), false);
  assert.equal(isUnacquired(failed), false);
});

test("re-runs when the only bad jobs never got a runner", () => {
  assert.equal(shouldRerun([ok, skipped, unacquired, unacquired], 1), true);
});

test("does not re-run when every job passed", () => {
  assert.equal(shouldRerun([ok, skipped], 1), false);
});

test("does not re-run when a job really failed", () => {
  assert.equal(shouldRerun([ok, unacquired, failed], 1), false);
});

test("does not re-run a job cancelled after it started", () => {
  assert.equal(shouldRerun([ok, unacquired, cancelledMidRun], 1), false);
});

test("stops at the attempt cap", () => {
  assert.equal(shouldRerun([unacquired], MAX_ATTEMPTS - 1), true);
  assert.equal(shouldRerun([unacquired], MAX_ATTEMPTS), false);
  assert.equal(shouldRerun([unacquired], 1, 1), false);
});

function harness(jobs, attempt) {
  const calls = [];
  const github = {
    paginate: async (_fn, params) => {
      calls.push(["list", params.filter]);
      return jobs;
    },
    rest: {
      actions: {
        listJobsForWorkflowRun: () => {},
        reRunWorkflowFailedJobs: async (p) => calls.push(["rerun", p.run_id]),
      },
    },
  };
  const context = {
    repo: { owner: "o", repo: "r" },
    payload: { workflow_run: { id: 42, run_attempt: attempt } },
  };
  return { github, context, core: { info: () => {} }, calls };
}

test("main re-runs the failed jobs of an eligible run", async () => {
  const h = harness([ok, unacquired], 1);
  await main(h);
  assert.deepEqual(h.calls, [["list", "latest"], ["rerun", 42]]);
});

test("main leaves an ineligible run alone", async () => {
  const h = harness([ok, failed], 1);
  await main(h);
  assert.deepEqual(h.calls, [["list", "latest"]]);
});
