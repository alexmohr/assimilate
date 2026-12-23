// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const {
  shouldRerun,
  isUnacquired,
  isPublishedCheck,
  main,
  MAX_ATTEMPTS,
  SUMMARY_JOB_NAME,
} = require("../rerun-unacquired-jobs");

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

const RUN_URL = "https://github.com/o/r/actions/runs/42/job/1";
const CHECK_URL = "https://github.com/o/r/runs/7";
const pendingGate = { conclusion: null, steps: [], runner_name: null, html_url: CHECK_URL };
const failedGate = { ...pendingGate, conclusion: "failure" };

test("a check without a link to an Actions run is not a job", () => {
  assert.equal(isPublishedCheck(failedGate), true);
  assert.equal(isPublishedCheck({ ...failed, html_url: RUN_URL }), false);
  assert.equal(isPublishedCheck(failed), false);
});

test("a red or pending published check does not block a re-run", () => {
  const job = { ...unacquired, html_url: RUN_URL };
  assert.equal(shouldRerun([ok, job, failedGate, pendingGate], 1), true);
});

test("a published check alone starts no re-run", () => {
  assert.equal(shouldRerun([ok, failedGate], 1), false);
});

test("a real failure still blocks a re-run next to a published check", () => {
  assert.equal(shouldRerun([unacquired, failedGate, { ...failed, html_url: RUN_URL }], 1), false);
});

test("the job that sums up others does not block a re-run, but starts none", () => {
  const summary = { ...failed, name: SUMMARY_JOB_NAME };
  assert.equal(shouldRerun([ok, unacquired, summary], 1), true);
  assert.equal(shouldRerun([ok, summary], 1), false);
  assert.equal(shouldRerun([unacquired, failed, summary], 1), false);
});

test("ci.yml has the summary job under that name", () => {
  const ci = fs.readFileSync(path.join(__dirname, "../../workflows/ci.yml"), "utf8");
  assert.ok(ci.includes(`\n    name: ${SUMMARY_JOB_NAME}\n`));
});

function pullRequestHarness(otherRuns) {
  const h = harness([ok, unacquired], 1);
  Object.assign(h.context.payload.workflow_run, {
    event: "pull_request",
    workflow_id: 5,
    head_branch: "topic",
    head_repository: { id: 1 },
  });
  h.github.rest.actions.listWorkflowRuns = async (params) => {
    h.calls.push(["runs", params.workflow_id, params.branch, params.event]);
    return { data: { workflow_runs: otherRuns } };
  };
  return h;
}

test("main leaves a run alone when its pull request has a newer one", async () => {
  const h = pullRequestHarness([
    { id: 43, head_repository: { id: 1 } },
    { id: 42, head_repository: { id: 1 } },
  ]);
  await main(h);
  assert.deepEqual(h.calls, [
    ["list", "latest"],
    ["runs", 5, "topic", "pull_request"],
  ]);
});

test("main re-runs the newest run of a pull request", async () => {
  const h = pullRequestHarness([
    { id: 43, head_repository: { id: 2 } },
    { id: 42, head_repository: { id: 1 } },
    { id: 41, head_repository: { id: 1 } },
  ]);
  await main(h);
  assert.deepEqual(h.calls.at(-1), ["rerun", 42]);
});

test("main leaves a run on the default branch alone once a newer commit has one", async () => {
  const h = pullRequestHarness([
    { id: 43, head_repository: { id: 1 } },
    { id: 42, head_repository: { id: 1 } },
  ]);
  Object.assign(h.context.payload.workflow_run, { event: "push", head_branch: "main" });
  await main(h);
  assert.deepEqual(h.calls, [
    ["list", "latest"],
    ["runs", 5, "main", "push"],
  ]);
});

test("main re-runs a merge queue run without looking for a newer one", async () => {
  const h = pullRequestHarness([{ id: 43, head_repository: { id: 1 } }]);
  Object.assign(h.context.payload.workflow_run, { event: "merge_group" });
  await main(h);
  assert.deepEqual(h.calls, [["list", "latest"], ["rerun", 42]]);
});
