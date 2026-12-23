// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { hasPublished, main } = require("../nightly-order");

const PUBLISHER = "Nightly Docker Publish / Multi-Arch Manifest (assimilate)";
const published = { name: PUBLISHER, status: "completed", conclusion: "success" };
const publishing = { name: PUBLISHER, status: "in_progress", conclusion: null };
const queued = { name: PUBLISHER, status: "queued", conclusion: null };
const failed = { name: PUBLISHER, status: "completed", conclusion: "failure" };
const skipped = { name: "Nightly Docker Publish", status: "completed", conclusion: "skipped" };
const building = {
  name: "Nightly Docker Publish / Publish assimilate (linux/amd64)",
  status: "in_progress",
  conclusion: null,
};
const other = { name: "Nightly Release / Publish nightly", status: "completed", conclusion: "success" };

test("a publish that started or passed counts, any other does not", () => {
  assert.equal(hasPublished([skipped, published], PUBLISHER), true);
  assert.equal(hasPublished([publishing], PUBLISHER), true);
  assert.equal(hasPublished([queued, failed, skipped, building, other], PUBLISHER), false);
  assert.equal(hasPublished([], PUBLISHER), false);
});

test("a newer publish of one image does not stand for the other", () => {
  const agent = "Nightly Docker Publish / Multi-Arch Manifest (assimilate-agent)";
  const agentFailed = { name: agent, status: "completed", conclusion: "failure" };
  assert.equal(hasPublished([published, agentFailed], agent), false);
  const agentPublished = { ...agentFailed, conclusion: "success" };
  assert.equal(hasPublished([failed, agentPublished], PUBLISHER), false);
});

/** Runs `main` as run number 5; `newer` maps run numbers to their jobs. */
async function decide(newer) {
  const run = { id: 1005, run_number: 5, workflow_id: 7, head_sha: "sha5" };
  const older = { id: 1004, run_number: 4, workflow_id: 7, head_sha: "sha4" };
  const runs = Object.keys(newer)
    .map(Number)
    .sort((a, b) => b - a)
    .map((n) => ({ id: 1000 + n, run_number: n, workflow_id: 7, head_sha: `sha${n}` }));
  const listed = [];
  const queries = [];
  const paginate = async (_fn, params) => {
    listed.push(params.run_id);
    return newer[params.run_id - 1000];
  };
  paginate.iterator = async function* (_fn, params) {
    queries.push(params);
    // One run a page, so the search has to go on to the next page.
    for (const entry of [...runs, run, older]) yield { data: [entry] };
  };
  const github = {
    paginate,
    rest: {
      actions: {
        listWorkflowRuns: () => {},
        listJobsForWorkflowRun: () => {},
        getWorkflowRun: async () => ({ data: run }),
      },
    },
  };
  const outputs = {};
  const notices = [];
  await main({
    github,
    context: { repo: { owner: "o", repo: "r" }, runId: run.id },
    core: { notice: (m) => notices.push(m), setOutput: (k, v) => (outputs[k] = v) },
    publisher: PUBLISHER,
  });
  return { superseded: outputs.superseded, notices, listed, queries };
}

test("the newest run publishes, without looking at older ones", async () => {
  const { superseded, notices, listed } = await decide({});
  assert.equal(superseded, false);
  assert.deepEqual(notices, []);
  assert.deepEqual(listed, []);
});

test("a run does not publish over a newer one", async () => {
  const { superseded, notices } = await decide({ 6: [published], 7: [queued] });
  assert.equal(superseded, true);
  assert.match(notices[0], /1006.*sha6/);
});

test("a newer run that has not published leaves the older one to publish", async () => {
  const { superseded, listed } = await decide({ 6: [failed], 7: [skipped, other] });
  assert.equal(superseded, false);
  assert.deepEqual(listed, [1007, 1006]);
});

test("only pushes to main are compared", async () => {
  const { queries } = await decide({});
  assert.equal(queries[0].event, "push");
  assert.equal(queries[0].branch, "main");
  assert.equal(queries[0].workflow_id, 7);
});

const workflow = (name) => readFileSync(join(__dirname, "..", "..", "workflows", name), "utf-8");

const PUBLISHING = ["publish-images.yml", "publish-demo-image.yml", "publish-release.yml"];

test("every publisher the workflows ask about is a job that exists", () => {
  const ci = workflow("ci.yml");
  for (const name of PUBLISHING) {
    const called = workflow(name);
    const [publisher, ...more] = [...called.matchAll(/publisher: "([^"]+)"/g)].map((m) => m[1]);
    assert.ok(publisher && more.length === 0, `${name} should check the nightly order once`);
    const [caller, job] = publisher.split(" / ");
    assert.ok(ci.includes(`\n    name: ${caller}\n`), `ci.yml has no job "${caller}"`);
    const jobName = called.split("\n").find((line) => line.startsWith(`    name: ${job}`));
    assert.ok(jobName, `${name} has no job "${job} ..."`);
    // Each job of a matrix moves a tag of its own, so it must ask about itself.
    assert.ok(!jobName.includes("matrix.") || jobName === `    name: ${job}`, jobName);
  }
});

test("nothing moves a nightly tag without the check", () => {
  const movesATag =
    /ROLLING_TAG|git\/refs\/tags|gh release (edit|create|upload|delete-asset)/;
  for (const name of PUBLISHING) {
    const moving = workflow(name)
      .split(/^ {6}- /m)
      .slice(1)
      .filter((step) => movesATag.test(step));
    assert.ok(moving.length > 0, `${name} no longer moves a tag`);
    for (const step of moving) {
      assert.match(step, /^ {8}if: .*steps\.order\.outputs\.superseded != 'true'$/m, name);
    }
  }
  // As one of the plain tags, the image build would push it unchecked.
  assert.doesNotMatch(workflow("ci.yml"), /value=nightly/);
});
