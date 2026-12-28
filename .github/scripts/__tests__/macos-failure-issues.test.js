// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { main, LABEL } = require("../macos-failure-issues");

const NAME = "Build Agent / Build Agent (macOS)";

const job = (conclusion, extra = {}) => ({
  name: NAME,
  labels: ["macos-latest"],
  conclusion,
  html_url: "https://example.test/job/1",
  steps: [
    { name: "Clippy", conclusion: "success" },
    { name: "Test", conclusion },
  ],
  ...extra,
});

/** A repository whose issues live across runs of the script. */
function repository() {
  const issues = [];
  const comments = [];
  const finish = async (runId, jobs) => {
    const listJobsForWorkflowRun = () => {};
    const github = {
      paginate: async (fn) => (fn === listJobsForWorkflowRun ? jobs : issues.map((i) => ({ ...i }))),
      rest: {
        actions: { listJobsForWorkflowRun },
        issues: {
          listForRepo: () => {},
          createLabel: async () => {
            throw Object.assign(new Error("exists"), { status: 422 });
          },
          create: async ({ title, body, labels }) => {
            const issue = { number: issues.length + 1, state: "open", title, body, labels };
            issues.push(issue);
            return { data: issue };
          },
          update: async ({ issue_number: number, body, state }) => {
            const issue = issues.find((i) => i.number === number);
            Object.assign(issue, { body, state: state ?? issue.state });
          },
          createComment: async ({ issue_number: number, body }) => comments.push([number, body]),
        },
      },
    };
    await main({
      github,
      context: {
        repo: { owner: "o", repo: "r" },
        payload: { workflow_run: { id: runId, head_sha: `sha${runId}` } },
      },
      core: { info: () => {} },
    });
  };
  return { issues, comments, finish };
}

test("a failed macOS job opens an issue that names the step and links the log", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  assert.equal(r.issues.length, 1);
  const [issue] = r.issues;
  assert.equal(issue.title, `macOS job failed on main: ${NAME}`);
  assert.deepEqual(issue.labels, [LABEL.name, "bug"]);
  assert.match(issue.body, /in the step "Test" at commit sha10: \[log of the job\]\(https:\/\/example\.test\/job\/1\)/);
});

test("a job that timed out without a failed step opens an issue too", async () => {
  const r = repository();
  await r.finish(10, [job("timed_out", { steps: undefined })]);
  assert.match(r.issues[0].body, /Failed at commit sha10/);
});

test("other jobs, and ones that never ran or were cancelled, open none", async () => {
  const r = repository();
  await r.finish(10, [
    job("failure", { labels: ["ubuntu-26.04"] }),
    job("failure", { labels: undefined }),
    job("cancelled", { steps: [] }),
    job("skipped", { steps: [] }),
    job("success"),
  ]);
  assert.deepEqual(r.issues, []);
});

test("a further failure is a comment, and the same run is reported once", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  await r.finish(10, [job("failure")]);
  assert.deepEqual(r.comments, []);
  await r.finish(11, [job("failure")]);
  assert.equal(r.issues.length, 1);
  assert.equal(r.comments.length, 1);
  assert.match(r.comments[0][1], /sha11/);
});

test("each job has an issue of its own", async () => {
  const r = repository();
  await r.finish(10, [job("failure"), job("failure", { name: "Desktop installer" })]);
  assert.equal(r.issues.length, 2);
});

test("the issue is closed once the job passes, and a new failure opens another", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  await r.finish(11, [job("success")]);
  assert.equal(r.issues[0].state, "closed");
  assert.match(r.comments[0][1], /^Closing: the job passed at commit sha11/);
  await r.finish(12, [job("failure")]);
  assert.deepEqual(r.issues.map((i) => i.state), ["closed", "open"]);
});

test("a re-run that passes closes the issue of its own run", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  await r.finish(10, [job("success")]);
  assert.equal(r.issues[0].state, "closed");
});

test("a run that is older than the last one that counted changes nothing", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  await r.finish(9, [job("success")]);
  assert.equal(r.issues[0].state, "open");
  await r.finish(12, [job("success")]);
  await r.finish(11, [job("failure")]);
  assert.deepEqual(r.issues.map((i) => i.state), ["closed"]);
});

test("an issue closed by hand is not opened again for the same run", async () => {
  const r = repository();
  await r.finish(10, [job("failure")]);
  r.issues[0].state = "closed";
  await r.finish(10, [job("failure")]);
  assert.equal(r.issues.length, 1);
});

test("an issue someone else labelled is left alone", async () => {
  const r = repository();
  r.issues.push({ number: 1, state: "open", title: "Mine", body: null });
  await r.finish(10, [job("success")]);
  assert.equal(r.issues[0].state, "open");
});
