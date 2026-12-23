// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const { beforeEach, test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const sync = require("../sync-pr-labels");
const refresh = require("../refresh-merge-conflict-labels");
const { MAX_ATTEMPTS } = require("../lib/mergeability");

const CONFLICT = sync.STATUS_LABELS.MERGE_CONFLICT.name;
const CI_FAILING = sync.STATUS_LABELS.CI_FAILING.name;
const PENDING = sync.STATUS_LABELS.PENDING.name;
const context = { repo: { owner: "o", repo: "r" } };

beforeEach((t) => {
  t.mock.method(globalThis, "setTimeout", (fn) => setImmediate(fn));
});

/**
 * A GitHub that keeps labels. `answers` is what successive pulls.get calls
 * report as `mergeable`; the last one repeats.
 */
function fakeGithub(prs, { ciConclusion = null, dispatchError } = {}) {
  const state = new Map(
    prs.map(({ number, answers, labels = [], draft = false, open = true }) => [
      number,
      { answers: [...answers], labels: new Set(labels), draft, open, reads: 0 },
    ]),
  );
  const dispatched = [];
  const gates = [];
  const github = {
    paginate: async (endpoint) =>
      endpoint === github.rest.pulls.list ? prs.map(({ number }) => ({ number })) : [],
    graphql: async () => ({ repository: { pullRequest: { reviewDecision: null } } }),
    rest: {
      pulls: {
        list: () => {},
        get: async ({ pull_number: number }) => {
          const pr = state.get(number);
          pr.reads += 1;
          const mergeable = pr.answers.length > 1 ? pr.answers.shift() : pr.answers[0];
          return {
            data: {
              number,
              mergeable,
              draft: pr.draft,
              state: pr.open ? "open" : "closed",
              labels: [...pr.labels].map((name) => ({ name })),
              head: { sha: "abc", ref: "b", repo: { full_name: "o/r" } },
              base: { repo: { full_name: "o/r" } },
              author_association: "OWNER",
              user: { login: "o" },
            },
          };
        },
      },
      issues: {
        createLabel: async () => {},
        addLabels: async ({ issue_number, labels }) => {
          for (const name of labels) state.get(issue_number).labels.add(name);
        },
        removeLabel: async ({ issue_number, name }) => {
          state.get(issue_number).labels.delete(name);
        },
      },
      repos: {
        createDispatchEvent: async (event) => {
          if (dispatchError) throw dispatchError;
          dispatched.push(event);
        },
      },
      actions: {
        listWorkflowRuns: async () => ({
          data: { workflow_runs: [{ conclusion: ciConclusion, created_at: "2026-01-01" }] },
        }),
      },
      checks: { listForRef: () => {}, create: async ({ output }) => gates.push(output.title) },
    },
  };
  const messages = { warnings: [], failures: [] };
  const core = {
    info: () => {},
    warning: (m) => messages.warnings.push(m),
    setFailed: (m) => messages.failures.push(m),
  };
  return {
    github,
    core,
    context,
    dispatched,
    gates,
    messages,
    labels: (number) => [...state.get(number).labels].sort(),
    reads: (number) => state.get(number).reads,
  };
}

const syncedPrs = (fake) => fake.dispatched.map((e) => [e.event_type, e.client_payload.pr_number]);

test("a refresh corrects only the wrong labels and asks for a full sync of those", async () => {
  const fake = fakeGithub([
    { number: 1, answers: [false] },
    { number: 2, answers: [true], labels: [CONFLICT, CI_FAILING] },
    { number: 3, answers: [false], labels: [CONFLICT] },
    { number: 4, answers: [true] },
  ]);
  await refresh(fake);
  assert.deepEqual([1, 2, 3, 4].map(fake.labels), [[CONFLICT], [CI_FAILING], [CONFLICT], []]);
  assert.deepEqual(syncedPrs(fake), [
    ["precheck-complete", 1],
    ["precheck-complete", 2],
  ]);
  assert.deepEqual(fake.messages.failures, []);
});

test("a refresh asks again until GitHub has computed the answer", async () => {
  const fake = fakeGithub([
    { number: 1, answers: [null, null, false] },
    { number: 2, answers: [true] },
  ]);
  await refresh(fake);
  assert.deepEqual(fake.labels(1), [CONFLICT]);
  assert.equal(fake.reads(1), 3);
  assert.equal(fake.reads(2), 1, "an answered PR is not asked again");
});

test("a refresh without an answer leaves the label as it is", async () => {
  const fake = fakeGithub([
    { number: 1, answers: [null], labels: [CONFLICT] },
    { number: 2, answers: [null] },
  ]);
  await refresh(fake);
  assert.deepEqual([1, 2].map(fake.labels), [[CONFLICT], []]);
  assert.equal(fake.reads(1), MAX_ATTEMPTS);
  assert.equal(fake.messages.warnings.length, 2);
  assert.deepEqual(fake.dispatched, []);
});

test("a refresh labels a draft without a full sync, and skips a PR closed meanwhile", async () => {
  const fake = fakeGithub([
    { number: 1, answers: [false], draft: true },
    { number: 2, answers: [null], open: false, labels: [CONFLICT] },
  ]);
  await refresh(fake);
  assert.deepEqual([1, 2].map(fake.labels), [[CONFLICT], [CONFLICT]]);
  assert.equal(fake.reads(2), 1);
  assert.deepEqual(fake.dispatched, []);
});

test("when the full sync cannot be requested the label stays wrong for the next refresh", async () => {
  const fake = fakeGithub(
    [
      { number: 1, answers: [false] },
      { number: 2, answers: [false], draft: true },
    ],
    { dispatchError: new Error("nope") },
  );
  await refresh(fake);
  assert.deepEqual([1, 2].map(fake.labels), [[], [CONFLICT]], "the other PR is still handled");
  assert.match(fake.messages.failures[0], /#1\./);
});

test("a sync shows a conflict next to failing CI", async () => {
  const fake = fakeGithub([{ number: 1, answers: [false] }], { ciConclusion: "failure" });
  await sync({ ...fake, prNumber: 1 });
  assert.deepEqual(fake.labels(1), [CI_FAILING, CONFLICT]);
  assert.deepEqual(fake.gates, [CI_FAILING]);
});

test("a conflict alone is the status and replaces the previous one", async () => {
  const ready = sync.STATUS_LABELS.READY_TO_MERGE.name;
  const fake = fakeGithub([{ number: 1, answers: [false], labels: [ready] }], {
    ciConclusion: "success",
  });
  await sync({ ...fake, prNumber: 1 });
  assert.deepEqual(fake.labels(1), [CONFLICT]);
  assert.deepEqual(fake.gates, [CONFLICT]);
});

test("a sync removes the label once the conflict is gone, not while that is unknown", async () => {
  const resolved = fakeGithub([{ number: 1, answers: [null, true], labels: [CONFLICT] }]);
  await sync({ ...resolved, prNumber: 1 });
  assert.deepEqual(resolved.labels(1), [PENDING]);

  const unknown = fakeGithub([{ number: 1, answers: [null], labels: [CONFLICT] }]);
  await sync({ ...unknown, prNumber: 1 });
  assert.deepEqual(unknown.labels(1), [CONFLICT]);
});

test("a sync of a draft touches only the conflict label", async () => {
  const fake = fakeGithub([{ number: 1, answers: [false], draft: true }]);
  await sync({ ...fake, prNumber: 1 });
  assert.deepEqual(fake.labels(1), [CONFLICT]);
  assert.deepEqual(fake.gates, []);
});

test("an auto-merge starts the refresh, and a failure to do so is only a warning", async () => {
  const fake = fakeGithub([]);
  await sync.announceMainUpdated(fake.github, fake.core, "o", "r");
  const [{ event_type: eventType }] = fake.dispatched;
  const workflow = readFileSync(
    join(__dirname, "..", "..", "workflows", "merge-conflict-labels.yml"),
    "utf-8",
  );
  assert.ok(workflow.includes(`types: [${eventType}]`), "the workflow must listen for the event");

  const failing = fakeGithub([], { dispatchError: new Error("nope") });
  await sync.announceMainUpdated(failing.github, failing.core, "o", "r");
  assert.equal(failing.messages.warnings.length, 1);
});

test("auto-merge reports whether it merged", async () => {
  const merge = (approved) =>
    sync.autoMergeIfApproved(
      {
        paginate: async () => [],
        rest: {
          pulls: { listFiles: {}, merge: async () => {} },
          git: { deleteRef: async () => {} },
        },
      },
      { info: () => {} },
      "o",
      "r",
      1,
      {
        head: { sha: "abc", ref: "b", repo: { full_name: "o/r" } },
        base: { repo: { full_name: "o/r" } },
      },
      approved,
    );
  assert.equal(await merge(true), true);
  assert.equal(await merge(false), false);
});
