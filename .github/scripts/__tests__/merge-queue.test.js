// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");

const sync = require("../sync-pr-labels.js");
const queue = require("../merge-queue.js");
const { MERGE_QUEUE_LABEL, QUEUE_CHECK_NAME, QUEUE_EVENT } = require("../lib/merge-queue.js");

const LABEL = MERGE_QUEUE_LABEL.name;
const BOT = "github-actions[bot]";
const PERSON = "maintainer";
const MINUTE = 60_000;
const START = Date.parse("2026-01-01T00:00:00Z");
const sha = (digit) => String(digit).repeat(40);
const MAIN = sha("a");
const context = { repo: { owner: "o", repo: "r" }, payload: { repository: { default_branch: "main" } } };

function httpError(status, message = `HTTP ${status}`) {
  return Object.assign(new Error(message), { status });
}

/** A GitHub that keeps pull requests, branches, runs, checks and labels. */
class FakeGithub {
  constructor() {
    this.clock = START;
    this.nextId = 1;
    this.main = MAIN;
    this.prs = new Map();
    this.refs = new Map();
    this.runs = [];
    this.checks = [];
    this.comments = [];
    this.merged = [];
    this.cancelled = [];
    this.dispatched = [];
    this.logs = [];
    this.commitDates = new Map();
    this.comparison = { status: "ahead", files: [] };
    this.jobs = [{ name: "Rust", conclusion: "failure", steps: [{}], runner_name: "r" }];
    this.errors = {};
    this.mergeStatus = 201;
    this.reader = this.client("github");
    this.writer = this.client("writer");
  }

  addPr(number, { by = BOT, files = ["crates/server/src/lib.rs"], queued = true, fork = false, approvedSha } = {}) {
    const head = sha(number);
    const pr = {
      number,
      state: "open",
      draft: false,
      author_association: "OWNER",
      labels: [],
      head: { sha: head, ref: `branch-${number}`, repo: { id: fork ? 2 : 1 } },
      base: { ref: "main", repo: { id: 1 } },
      files: files.map((filename) => ({ filename })),
      events: [],
      reviews: [{ user: { login: BOT }, state: "COMMENTED", commit_id: approvedSha ?? head, submitted_at: "2026-01-01" }],
    };
    this.prs.set(number, pr);
    this.pushed(head);
    this.checks.push({ id: this.nextId++, name: sync.GATE_CHECK_NAME, head_sha: head, status: "completed", conclusion: "success" });
    if (queued) this.label(number, by);
    return pr;
  }

  /** The CI run GitHub starts when `head` is pushed. */
  pushed(head) {
    this.clock += MINUTE;
    this.runs.push({ id: this.nextId++, workflow: "ci.yml", event: "pull_request", head_sha: head, created_at: this.time() });
  }

  time() {
    return new Date(this.clock).toISOString();
  }

  label(number, login, event = "labeled") {
    this.clock += MINUTE;
    const pr = this.prs.get(number);
    pr.labels = pr.labels.filter(({ name }) => name !== LABEL);
    if (event === "labeled") pr.labels.push({ name: LABEL });
    pr.events.push({ id: this.nextId++, event, label: { name: LABEL }, actor: { login }, created_at: this.time() });
  }

  testBranches() {
    return [...this.refs.keys()];
  }

  finish(conclusion, workflows = queue.TEST_WORKFLOWS) {
    for (const run of this.runs) {
      if (run.event !== "workflow_dispatch" || run.status === "completed" || !workflows.includes(run.workflow)) continue;
      Object.assign(run, { status: "completed", conclusion });
    }
  }

  client(who) {
    const fail = (name) => {
      if (this.errors[name]) throw this.errors[name];
    };
    const only = (expected, name) => assert.equal(who, expected, `${name} must be called with ${expected}`);
    const lists = {
      pullsList: () => [...this.prs.values()].filter(({ state }) => state === "open"),
      listFiles: ({ pull_number }) => this.prs.get(pull_number).files,
      listReviews: ({ pull_number }) => this.prs.get(pull_number).reviews,
      listEvents: ({ issue_number }) => this.prs.get(issue_number).events,
      listForRef: ({ ref, check_name }) => this.checks.filter((c) => c.head_sha === ref && c.name === check_name),
      listJobs: () => this.jobs,
      listMatchingRefs: () => [...this.refs].map(([ref, target]) => ({ ref: `refs/heads/${ref}`, object: { sha: target } })),
    };
    return {
      paginate: async (list, params) => list(params),
      graphql: async () => ({ repository: { pullRequest: { reviewDecision: null } } }),
      rest: {
        pulls: {
          list: lists.pullsList,
          listFiles: lists.listFiles,
          listReviews: lists.listReviews,
          get: async ({ pull_number }) => ({ data: this.prs.get(pull_number) }),
          merge: async ({ pull_number, sha: head, merge_method }) => {
            only("writer", "merge");
            fail("merge");
            this.merged.push({ number: pull_number, sha: head, merge_method });
            this.prs.get(pull_number).state = "closed";
            this.main = sha("b");
          },
        },
        issues: {
          listEvents: lists.listEvents,
          createLabel: async () => {},
          addLabels: async ({ issue_number }) => this.label(issue_number, BOT),
          removeLabel: async ({ issue_number }) => {
            only("github", "removeLabel");
            fail("removeLabel");
            this.label(issue_number, BOT, "unlabeled");
          },
          createComment: async ({ issue_number, body }) => this.comments.push({ number: issue_number, body }),
        },
        checks: {
          listForRef: lists.listForRef,
          create: async (check) => {
            only("github", "checks.create");
            this.checks.push({ id: this.nextId++, ...check });
          },
        },
        git: {
          listMatchingRefs: lists.listMatchingRefs,
          getRef: async () => ({ data: { object: { sha: this.main } } }),
          createRef: async ({ ref, sha: target }) => {
            only("writer", "createRef");
            this.refs.set(ref.replace("refs/heads/", ""), target);
          },
          deleteRef: async ({ ref }) => {
            only("writer", "deleteRef");
            fail("deleteRef");
            this.refs.delete(ref.replace("heads/", ""));
            this.deleted = [...(this.deleted ?? []), ref];
          },
        },
        repos: {
          getCollaboratorPermissionLevel: async ({ username }) => ({
            data: { permission: username === PERSON ? "write" : "read" },
          }),
          getCommit: async ({ ref }) => ({
            data: { commit: { committer: { date: this.commitDates.get(ref) } } },
          }),
          compareCommitsWithBasehead: async () => ({ data: this.comparison }),
          createDispatchEvent: async ({ event_type }) => this.dispatched.push(event_type),
          merge: async ({ base, head }) => {
            only("writer", "repos.merge");
            fail("testMerge");
            const result = `${this.nextId++}`.padStart(40, "f");
            this.commitDates.set(result, this.time());
            this.refs.set(base, result);
            this.lastTested = head;
            return { status: this.mergeStatus };
          },
        },
        actions: {
          listJobsForWorkflowRun: lists.listJobs,
          listWorkflowRuns: async ({ workflow_id, event, branch, head_sha }) => ({
            data: {
              workflow_runs: this.runs.filter(
                (run) =>
                  run.workflow === workflow_id &&
                  run.event === event &&
                  (!branch || run.head_branch === branch) &&
                  (!head_sha || run.head_sha === head_sha),
              ),
            },
          }),
          createWorkflowDispatch: async ({ workflow_id, ref }) => {
            only("writer", "createWorkflowDispatch");
            fail("dispatch");
            this.runs.push({
              id: this.nextId++,
              name: workflow_id,
              workflow: workflow_id,
              event: "workflow_dispatch",
              head_branch: ref,
              head_sha: this.refs.get(ref),
              status: "in_progress",
              conclusion: null,
              run_attempt: 1,
              html_url: `https://example.invalid/${workflow_id}`,
              created_at: this.time(),
            });
          },
          cancelWorkflowRun: async ({ run_id }) => {
            fail("cancel");
            this.cancelled.push(run_id);
          },
        },
      },
    };
  }

  async advance(options = {}) {
    const core = { info: (m) => this.logs.push(m), warning: (m) => this.logs.push(m) };
    await queue.main({
      github: this.reader,
      writer: this.writer,
      context,
      core,
      now: () => this.clock,
      ...options,
    });
  }
}

const mergedNumbers = (gh) => gh.merged.map(({ number }) => number);
const queueChecks = (gh) => gh.checks.filter(({ name }) => name === QUEUE_CHECK_NAME);

test("a queued pull request is tested on top of main, then merged", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  assert.deepEqual(gh.testBranches(), [`merge-queue/pr-1-${sha(1)}-${MAIN}`]);
  assert.equal(gh.lastTested, sha(1));
  assert.deepEqual(mergedNumbers(gh), []);

  gh.finish("success", ["ci.yml"]);
  await gh.advance();
  assert.deepEqual(mergedNumbers(gh), [], "every workflow has to pass");

  gh.finish("success");
  await gh.advance();
  assert.deepEqual(gh.merged, [{ number: 1, sha: sha(1), merge_method: "squash" }]);
  assert.ok(gh.deleted.includes("heads/branch-1"));
  assert.deepEqual(gh.testBranches(), []);
  assert.deepEqual(gh.comments, []);
});

test("without now, the real clock is used", async () => {
  const gh = new FakeGithub();
  await gh.advance({ now: undefined });
  assert.deepEqual(gh.logs, ["Nothing to test."]);
});

test("pull requests are tested one at a time, longest waiting first", async () => {
  const gh = new FakeGithub();
  gh.addPr(1, { queued: false });
  gh.addPr(2);
  gh.addPr(3, { queued: false });
  gh.label(1, PERSON);
  await gh.advance();
  await gh.advance();
  assert.deepEqual(gh.testBranches(), [`merge-queue/pr-2-${sha(2)}-${MAIN}`]);
  gh.finish("success");
  await gh.advance();
  assert.deepEqual(mergedNumbers(gh), [2]);
  assert.deepEqual(gh.testBranches(), [`merge-queue/pr-1-${sha(1)}-${sha("b")}`], "on top of the new main");
});

test("a failed test takes the pull request out and the next one is tested", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  gh.addPr(2);
  await gh.advance();
  gh.finish("failure", ["ci.yml"]);
  await gh.advance();
  assert.deepEqual(mergedNumbers(gh), []);
  assert.deepEqual(gh.prs.get(1).labels, []);
  assert.equal(gh.comments[0].number, 1);
  assert.match(gh.comments[0].body, /\[ci\.yml\]\(https:\/\/example\.invalid\/ci\.yml\) ended with `failure`/);
  assert.deepEqual(
    queueChecks(gh).map(({ head_sha, conclusion }) => [head_sha, conclusion]),
    [[sha(1), "failure"]],
  );
  assert.equal(gh.cancelled.length, 1, "the other workflow is stopped");
  assert.match(gh.testBranches()[0], /pr-2-/);
});

test("queueing the same commit again ignores its earlier failed test", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  gh.finish("failure");
  await gh.advance();
  gh.label(1, PERSON);
  await gh.advance();
  await gh.advance();
  assert.equal(gh.comments.length, 1);
  gh.finish("success");
  await gh.advance();
  assert.deepEqual(mergedNumbers(gh), [1]);
});

test("a job that never got a runner does not fail the test", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  gh.finish("failure", ["ci.yml"]);
  gh.jobs = [{ name: "macOS", conclusion: "cancelled", steps: [], runner_name: "" }];
  await gh.advance();
  assert.deepEqual(gh.comments, []);
  assert.equal(gh.testBranches().length, 1);
});

test("a cancelled run fails the test", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  gh.finish("cancelled");
  await gh.advance();
  assert.match(gh.comments[0].body, /`cancelled`/);
});

test("a test starts over when main moved, except by recaptured screenshots", async () => {
  const cases = [
    [{ status: "ahead", files: [{ filename: "docs/assets/screenshots/a.png" }] }, true],
    [{ status: "ahead", files: [{ filename: "docs/assets/screenshots/a.png" }, { filename: "Cargo.toml" }] }, false],
    [{ status: "ahead", files: [{ filename: "website/assets/shots/a.png", previous_filename: "a.png" }] }, false],
    [{ status: "ahead", files: Array(queue.MAX_COMPARED_FILES).fill({ filename: "website/assets/shots/a.png" }) }, false],
    [{ status: "diverged" }, false],
  ];
  for (const [comparison, stands] of cases) {
    const gh = new FakeGithub();
    gh.addPr(1);
    await gh.advance();
    gh.finish("success");
    gh.main = sha("c");
    gh.comparison = comparison;
    await gh.advance();
    assert.deepEqual(mergedNumbers(gh), stands ? [1] : []);
    if (!stands) assert.deepEqual(gh.testBranches(), [`merge-queue/pr-1-${sha(1)}-${sha("c")}`]);
  }
});

test("leaving the queue or pushing a commit stops the test", async () => {
  for (const change of [
    (gh) => gh.label(1, PERSON, "unlabeled"),
    (gh) => {
      gh.prs.get(1).head.sha = sha(9);
    },
  ]) {
    const gh = new FakeGithub();
    gh.addPr(1);
    await gh.advance();
    change(gh);
    await gh.advance();
    assert.deepEqual(gh.testBranches(), []);
    assert.equal(gh.cancelled.length, 2);
    assert.deepEqual(gh.comments, []);
  }
});

test("a passed test is not merged once the pull request may not be", async () => {
  const cases = {
    draft: (gh) => (gh.prs.get(1).draft = true),
    "other base": (gh) => (gh.prs.get(1).base.ref = "other"),
    "gate failed": (gh) =>
      gh.checks.push({ id: gh.nextId++, name: sync.GATE_CHECK_NAME, head_sha: sha(1), status: "completed", conclusion: "failure" }),
    "approval of another commit": (gh) => (gh.prs.get(1).reviews[0].commit_id = sha(9)),
  };
  for (const [name, change] of Object.entries(cases)) {
    const gh = new FakeGithub();
    gh.addPr(1);
    await gh.advance();
    gh.finish("success");
    change(gh);
    await gh.advance();
    assert.deepEqual(mergedNumbers(gh), [], name);
    assert.deepEqual(gh.testBranches(), [], name);
    assert.equal(gh.prs.get(1).labels.length, 1, `${name}: it stays queued`);
  }
});

test("a commit pushed while the queue looks at the list is not tested", async () => {
  const gh = new FakeGithub();
  const pr = gh.addPr(1);
  gh.reader.rest.pulls.get = async () => ({ data: { ...pr, head: { ...pr.head, sha: sha(9) } } });
  await gh.advance();
  assert.deepEqual(gh.testBranches(), []);
});

test("a change to the rails needs a person who queued this commit", async () => {
  const files = [".github/workflows/ci.yml"];
  const started = async (setUp) => {
    const gh = new FakeGithub();
    setUp(gh);
    await gh.advance();
    return gh.testBranches().length === 1;
  };
  assert.equal(await started((gh) => gh.addPr(1, { files, by: PERSON })), true);
  assert.equal(await started((gh) => gh.addPr(1, { files, by: BOT })), false);
  assert.equal(await started((gh) => gh.addPr(1, { files, by: "triager" })), false);
  assert.equal(await started((gh) => gh.addPr(1, { files, by: null })), false);
  assert.equal(
    await started((gh) => {
      gh.addPr(1, { files, by: PERSON });
      gh.pushed(sha(1));
    }),
    false,
    "the commit is newer than the label",
  );
  assert.equal(
    await started((gh) => {
      gh.addPr(1, { files, by: PERSON });
      gh.runs = [];
    }),
    false,
    "nothing says when the commit was pushed",
  );
});

test("the kill switch stops what the automation queued, not what a person did", async () => {
  for (const [by, tests] of [
    [BOT, 0],
    [PERSON, 1],
  ]) {
    const gh = new FakeGithub();
    gh.addPr(1, { by });
    await gh.advance({ autoMergeEnabledRaw: "false" });
    assert.equal(gh.testBranches().length, tests);
  }
});

test("a label without a matching event is not a place in the queue", async () => {
  const gh = new FakeGithub();
  gh.addPr(1).events = [];
  await gh.advance();
  assert.deepEqual(gh.testBranches(), []);
});

test("a pull request that conflicts or adds nothing leaves the queue", async () => {
  const conflict = new FakeGithub();
  conflict.addPr(1);
  conflict.errors.testMerge = httpError(409);
  await conflict.advance();
  assert.match(conflict.comments[0].body, /conflicts with `main`/);
  assert.deepEqual(conflict.testBranches(), []);

  const empty = new FakeGithub();
  empty.addPr(1);
  empty.mergeStatus = 204;
  await empty.advance();
  assert.match(empty.comments[0].body, /already contains/);
  assert.deepEqual(empty.testBranches(), []);
});

test("an unexpected error cleans up, fails the run and keeps the place", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  gh.errors.dispatch = httpError(403);
  await assert.rejects(gh.advance(), /HTTP 403/);
  assert.deepEqual(gh.testBranches(), []);
  assert.equal(gh.prs.get(1).labels.length, 1);
});

test("a merge GitHub refuses is reported, another error is not swallowed", async () => {
  const refused = new FakeGithub();
  refused.addPr(1);
  await refused.advance();
  refused.finish("success");
  refused.errors.merge = httpError(405, "Not allowed");
  await refused.advance();
  assert.match(refused.comments[0].body, /refused the merge: Not allowed/);
  assert.deepEqual(refused.testBranches(), []);

  const broken = new FakeGithub();
  broken.addPr(1);
  await broken.advance();
  broken.finish("success");
  broken.errors.merge = httpError(500);
  await assert.rejects(broken.advance(), /HTTP 500/);
  assert.equal(broken.testBranches().length, 1, "the next run tries the merge again");
});

test("a fork's branch is left alone", async () => {
  const gh = new FakeGithub();
  const pr = gh.addPr(1, { fork: true });
  pr.reviews = [{ user: { login: PERSON }, state: "APPROVED", commit_id: sha(1), submitted_at: "2026-01-01" }];
  await gh.advance();
  gh.finish("success");
  await gh.advance();
  assert.deepEqual(mergedNumbers(gh), [1]);
  assert.ok(!gh.deleted.includes("heads/branch-1"));
});

test("a workflow that never started is started again, one that hangs fails", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  const [lost] = [...gh.refs.values()];
  gh.runs = gh.runs.filter(({ event }) => event === "pull_request");
  await gh.advance();
  assert.equal([...gh.refs.values()][0], lost, "it may still show up");
  gh.clock += queue.START_GRACE_MS + 1;
  await gh.advance();
  assert.notEqual([...gh.refs.values()][0], lost);

  gh.clock += queue.TEST_TIMEOUT_MS + 1;
  await gh.advance();
  assert.match(gh.comments[0].body, /did not finish within 6 hours/);
});

test("things that are already gone do not stop the queue, other errors do", async () => {
  const setUp = async () => {
    const gh = new FakeGithub();
    gh.addPr(1);
    await gh.advance();
    gh.finish("failure", ["ci.yml"]);
    return gh;
  };
  const gone = await setUp();
  Object.assign(gone.errors, { cancel: httpError(409), deleteRef: httpError(422), removeLabel: httpError(404) });
  await gone.advance();
  assert.equal(gone.comments.length, 1);

  for (const call of ["cancel", "deleteRef", "removeLabel"]) {
    const gh = await setUp();
    gh.errors[call] = httpError(500);
    await assert.rejects(gh.advance(), /HTTP 500/, call);
  }
});

test("a branch the queue did not make is not touched", async () => {
  const gh = new FakeGithub();
  gh.refs.set("merge-queue/something", MAIN);
  await gh.advance();
  assert.deepEqual(gh.testBranches(), ["merge-queue/something"]);
});

async function queueFromSync(gh, options = {}) {
  const pr = gh.prs.get(1);
  await sync.queueIfApproved(gh.reader, { info: (m) => gh.logs.push(m) }, "o", "r", 1, pr, {
    queued: pr.labels.length > 0,
    autoMerge: true,
    approvalCoversHead: true,
    ...options,
  });
}

test("the label sync queues a ready pull request and starts the queue", async () => {
  const gh = new FakeGithub();
  gh.addPr(1, { queued: false });
  await queueFromSync(gh);
  assert.equal(gh.prs.get(1).labels.length, 1);
  await queueFromSync(gh);
  assert.equal(gh.prs.get(1).events.length, 1, "it is not queued twice");
  assert.deepEqual(gh.dispatched, [QUEUE_EVENT, QUEUE_EVENT]);
});

test("the label sync leaves to a person what auto-merge would", async () => {
  const cases = [
    [{}, { autoMerge: false }, /switched off/],
    [{}, { approvalCoversHead: false }, /exact commit/],
    [{}, { approvalCoversHead: undefined }, /exact commit/],
    [{ files: ["deny.toml"] }, {}, /changes deny\.toml/],
  ];
  for (const [pr, options, message] of cases) {
    const gh = new FakeGithub();
    gh.addPr(1, { queued: false, ...pr });
    await queueFromSync(gh, options);
    assert.deepEqual(gh.prs.get(1).labels, []);
    assert.deepEqual(gh.dispatched, []);
    assert.match(gh.logs.at(-1), message);
  }
});

test("a commit that failed in the queue is not queued again by itself", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  await gh.advance();
  gh.finish("failure");
  await gh.advance();
  await queueFromSync(gh);
  assert.deepEqual(gh.prs.get(1).labels, []);
  assert.match(gh.logs.at(-1), /already failed in the merge queue/);
});

test("a pull request a person took out stays out, and its test is stopped", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  gh.label(1, PERSON, "unlabeled");
  await queueFromSync(gh);
  assert.deepEqual(gh.prs.get(1).labels, []);
  assert.deepEqual(gh.dispatched, [QUEUE_EVENT]);
});

test("a pull request the sync itself took out after a push is queued again", async () => {
  const gh = new FakeGithub();
  gh.addPr(1);
  gh.label(1, BOT, "unlabeled");
  await queueFromSync(gh);
  assert.equal(gh.prs.get(1).labels.length, 1);
});

/** Runs the whole label sync for a pull request whose checks all passed. */
async function fullSync(gh, options) {
  const pr = gh.prs.get(1);
  pr.mergeable = true;
  pr.labels.push({ name: sync.REVIEW_VERDICT_LABELS.APPROVED.name });
  pr.events.push({
    id: gh.nextId++,
    event: "labeled",
    label: { name: sync.REVIEW_VERDICT_LABELS.APPROVED.name },
    actor: { login: BOT },
  });
  gh.runs.at(-1).conclusion = "success";
  for (const name of ["Coverage Diff Check", "Duplicate Code Check"]) {
    gh.checks.push({ id: gh.nextId++, name, head_sha: sha(1), status: "completed", conclusion: "success" });
  }
  const { rest } = gh.reader;
  const forEvent = rest.actions.listWorkflowRuns;
  rest.actions.listWorkflowRuns = (params) => forEvent({ event: "pull_request", ...params });
  const byName = rest.checks.listForRef;
  rest.checks.listForRef = (params) =>
    params.check_name ? byName(params) : gh.checks.filter((c) => c.head_sha === params.ref);
  const added = [];
  const removed = [];
  rest.issues.addLabels = async ({ labels }) => added.push(...labels);
  rest.issues.removeLabel = async ({ name }) => removed.push(name);
  rest.pulls.merge = async () => gh.merged.push({ number: 1 });
  rest.git.deleteRef = async () => {};
  const core = { info: () => {}, warning: () => {} };
  await sync({ github: gh.reader, context, core, prNumber: 1, autoMergeEnabled: true, ...options });
  return { added, removed };
}

test("the full sync queues while the queue is on, and merges while it is off", async () => {
  const on = new FakeGithub();
  on.addPr(1, { queued: false });
  assert.deepEqual((await fullSync(on, { mergeQueueEnabled: true })).added, ["ready to merge", LABEL]);
  assert.deepEqual(on.merged, []);

  const off = new FakeGithub();
  off.addPr(1, { queued: false });
  assert.deepEqual((await fullSync(off)).added, ["ready to merge"]);
  assert.deepEqual(mergedNumbers(off), [1]);
});

test("a commit that failed in the queue stays ready to merge", async () => {
  const gh = new FakeGithub();
  gh.addPr(1, { queued: false });
  gh.checks.push({ id: gh.nextId++, name: QUEUE_CHECK_NAME, head_sha: sha(1), status: "completed", conclusion: "failure" });
  assert.deepEqual((await fullSync(gh, { mergeQueueEnabled: true })).added, ["ready to merge"]);
});

test("a push takes the pull request out of the queue", async () => {
  const gh = new FakeGithub();
  gh.addPr(1, { by: PERSON });
  const { removed } = await fullSync(gh, { mergeQueueEnabled: true, eventAction: "synchronize" });
  assert.ok(removed.includes(LABEL));
});

test("the workflows are wired to the queue", () => {
  const workflow = (name) => readFileSync(join(__dirname, "../../workflows", name), "utf8");
  for (const name of queue.TEST_WORKFLOWS) {
    assert.match(workflow(name), /^ {2}workflow_dispatch:$/m, `${name} can be started on a test branch`);
  }
  for (const name of ["pr-status-labels.yml", "claude-review.yml"]) {
    assert.match(workflow(name), /mergeQueueEnabled: process\.env\.MERGE_QUEUE_ENABLED === "true"/);
    assert.doesNotMatch(workflow(name), /secrets\.MERGE_QUEUE_TOKEN \}\}/, `${name} must not get the token`);
  }
  assert.ok(workflow("merge-queue.yml").includes(`types: [${QUEUE_EVENT}]`));
  assert.match(workflow("merge-queue.yml"), /branches: \["merge-queue\/\*\*"\]/);
  assert.ok(workflow("pr-status-labels.yml").includes(`"${LABEL}"]`));
  // The screenshots the capture job commits are what the queue ignores.
  for (const path of queue.GENERATED_PATHS) assert.ok(workflow("ci.yml").includes(path.replace(/\/$/, "")));
});
