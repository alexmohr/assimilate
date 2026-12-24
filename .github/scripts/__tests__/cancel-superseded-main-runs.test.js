// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { isPublishing, main } = require("../cancel-superseded-main-runs");
const { BASE_SLACK_MS, mayBeBase } = require("../lib/coverage-need");

const HOUR = 60 * 60 * 1000;
const START = Date.parse("2026-12-23T10:00:00Z");
const at = (hours) => new Date(START + hours * HOUR).toISOString();

/** The run of the `n`th commit on `main`, pushed `n` hours after the start. */
function mainRun(n, status = "queued") {
  return { id: 100 + n, run_number: n, status, head_sha: `sha${n}`, created_at: at(n) };
}

const building = { name: "Rust (fmt + clippy + test)", status: "in_progress", conclusion: null };
const nightlyTests = { name: "Nightly Tests (no coverage)", status: "completed", conclusion: "success" };
const publishing = { name: "Nightly Docker Publish / Publish x", status: "in_progress", conclusion: null };
const published = { name: "Nightly Release / Publish nightly", status: "completed", conclusion: "success" };
const waiting = { name: "Nightly Docker Publish / Publish x", status: "queued", conclusion: null };

test("only a job that is publishing a nightly right now counts", () => {
  assert.equal(isPublishing([building, publishing]), true);
  assert.equal(isPublishing([building, nightlyTests, waiting, published]), false);
});

test("a commit may be the base of the runs started while it was main", () => {
  const during = (time) => mayBeBase(mainRun(1), mainRun(2), [time]);
  assert.equal(during(START + 1.5 * HOUR), true);
  assert.equal(during(START + 2 * HOUR + BASE_SLACK_MS), true);
  assert.equal(during(START + 1 * HOUR - BASE_SLACK_MS), true);
  assert.equal(during(START + 2 * HOUR + BASE_SLACK_MS + 1), false);
  assert.equal(during(START + 1 * HOUR - BASE_SLACK_MS - 1), false);
  assert.equal(mayBeBase(mainRun(1), mainRun(2), []), false);
});

/**
 * Runs `main`. `pulls` are the hours at which the open pull requests' runs
 * started, `jobs` and `coverage` are by run id, `cancelError` is by run id.
 */
async function cancelled({ runs, pulls = [], jobs = {}, coverage = [], cancelError = {} }) {
  const calls = [];
  const queries = [];
  const listJobs = () => {};
  const listPulls = () => {};
  const github = {
    paginate: async (fn, params) => {
      if (fn === listJobs) return jobs[params.run_id] ?? [building];
      queries.push(params);
      return pulls.map((_, index) => ({ head: { sha: `pr${index}` } }));
    },
    rest: {
      pulls: { list: listPulls },
      actions: {
        listJobsForWorkflowRun: listJobs,
        listWorkflowRuns: async (params) => {
          queries.push(params);
          if (params.event === "push") return { data: { workflow_runs: runs } };
          const index = Number(params.head_sha.slice(2));
          return { data: { workflow_runs: [{ created_at: at(pulls[index]) }] } };
        },
        listWorkflowRunArtifacts: async ({ run_id: id, name }) => ({
          data: { artifacts: coverage.includes(id) ? [{ name, expired: false }] : [] },
        }),
        cancelWorkflowRun: async ({ run_id: id }) => {
          if (cancelError[id]) throw cancelError[id];
          calls.push(id);
        },
      },
    },
  };
  const messages = [];
  await main({
    github,
    context: { repo: { owner: "o", repo: "r" }, payload: { repository: { default_branch: "main" } } },
    core: { info: (message) => messages.push(message) },
  });
  return { calls, messages, queries };
}

test("every unfinished run but the newest is cancelled", async () => {
  const runs = [mainRun(2, "in_progress"), mainRun(4), mainRun(3), mainRun(1, "completed")];
  const { calls, queries } = await cancelled({ runs });
  assert.deepEqual(calls, [103, 102]);
  assert.equal(queries[0].branch, "main");
  assert.equal(queries[1].base, "main");
  assert.equal(queries[1].state, "open");
});

test("nothing is looked up when no older run is unfinished", async () => {
  const { calls, queries } = await cancelled({ runs: [mainRun(2), mainRun(1, "completed")] });
  assert.deepEqual(calls, []);
  assert.equal(queries.length, 1);
});

test("a run that is publishing finishes", async () => {
  const { calls, messages } = await cancelled({
    runs: [mainRun(3), mainRun(2), mainRun(1)],
    jobs: { 102: [published, publishing] },
  });
  assert.deepEqual(calls, [101]);
  assert.match(messages[0], /Kept run 102 .*publishing/);
});

test("a run whose coverage an open pull request needs finishes", async () => {
  const runs = [mainRun(3), mainRun(2), mainRun(1)];
  const { calls, messages } = await cancelled({ runs, pulls: [1.5, 3.5] });
  assert.deepEqual(calls, [102]);
  assert.match(messages[1], /Kept run 101 .*coverage/);
});

test("once its coverage is in, such a run is cancelled too", async () => {
  const { calls } = await cancelled({ runs: [mainRun(2), mainRun(1)], pulls: [1.5], coverage: [101] });
  assert.deepEqual(calls, [101]);
});

test("a run that just finished does not stop the others, another error does", async () => {
  const runs = [mainRun(3), mainRun(2), mainRun(1)];
  const finished = Object.assign(new Error("done"), { status: 409 });
  assert.deepEqual((await cancelled({ runs, cancelError: { 102: finished } })).calls, [101]);
  const denied = Object.assign(new Error("denied"), { status: 403 });
  await assert.rejects(cancelled({ runs, cancelError: { 102: denied } }), /denied/);
});

test("ci.yml's publishing jobs are the ones recognised", () => {
  const ci = readFileSync(join(__dirname, "..", "..", "workflows", "ci.yml"), "utf-8");
  const callers = ci
    .split(/^ {2}(?=[\w-]+:$)/m)
    .filter((job) => job.includes("uses: ./.github/workflows/publish-"))
    .map((job) => /^ {4}name: (.+)$/m.exec(job)[1]);
  assert.equal(callers.length, 3);
  for (const name of callers) {
    assert.equal(isPublishing([{ name: `${name} / Publish`, status: "in_progress" }]), true, name);
  }
});
