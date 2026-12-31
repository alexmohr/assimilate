// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const assert = require("node:assert/strict");
const test = require("node:test");

const { verdictArtifactName, verdictCameFromReviewRun } = require("../lib/review-provenance.js");
const { approvalHasAReviewRun } = require("../sync-pr-labels.js");

const REVIEW_RUN = { path: ".github/workflows/claude-review.yml", event: "repository_dispatch" };
const PR = {
  author_association: "OWNER",
  head: { sha: "head", repo: { id: 1 } },
  base: { repo: { id: 1 } },
};

// `runs` are the workflow runs that uploaded an artifact named `name`.
function fakeGithub(name, runs) {
  const listArtifactsForRepo = () => {};
  return {
    paginate: async (method, args) => {
      assert.equal(method, listArtifactsForRepo);
      return args.name === name ? runs.map((run, id) => ({ workflow_run: run && { id } })) : [];
    },
    rest: {
      actions: { listArtifactsForRepo, getWorkflowRun: async ({ run_id: id }) => ({ data: runs[id] }) },
    },
  };
}

test("only_a_review_run_of_this_repository_proves_a_verdict", async () => {
  const name = verdictArtifactName("claude-approved", 7, "head");
  const cases = [
    { runs: [REVIEW_RUN], expected: true },
    { runs: [{ ...REVIEW_RUN, event: "workflow_run" }], expected: true },
    { runs: [{ ...REVIEW_RUN, event: "issue_comment", path: `${REVIEW_RUN.path}@refs/heads/main` }], expected: true },
    { runs: [], expected: false },
    { runs: [null], expected: false },
    // A PR's own version of the workflow, and another workflow.
    { runs: [{ ...REVIEW_RUN, event: "pull_request" }], expected: false },
    { runs: [{ ...REVIEW_RUN, path: ".github/workflows/ci.yml" }], expected: false },
    { runs: [{ ...REVIEW_RUN, event: "push" }, REVIEW_RUN], expected: true },
  ];
  for (const { runs, expected } of cases) {
    const github = fakeGithub(name, runs);
    assert.equal(
      await verdictCameFromReviewRun(github, "o", "r", "claude-approved", 7, "head"),
      expected,
      JSON.stringify(runs),
    );
  }
});

test("a_run_for_another_pr_commit_or_verdict_proves_nothing", async () => {
  for (const name of ["claude-approved-pr-8-head", "claude-approved-pr-7-older", "claude-changes-requested-pr-7-head"]) {
    const github = fakeGithub(name, [REVIEW_RUN]);
    assert.equal(await verdictCameFromReviewRun(github, "o", "r", "claude-approved", 7, "head"), false, name);
  }
});

test("auto_merge_on_the_label_alone_needs_a_review_run", async () => {
  const messages = [];
  const core = { info: (message) => messages.push(message) };
  const proven = fakeGithub("claude-approved-pr-7-head", [REVIEW_RUN]);
  assert.equal(await approvalHasAReviewRun(proven, core, "o", "r", 7, PR, null), true);
  assert.deepEqual(messages, []);

  const forged = fakeGithub("claude-approved-pr-7-head", []);
  assert.equal(await approvalHasAReviewRun(forged, core, "o", "r", 7, PR, null), false);
  assert.match(messages.join("\n"), /no review run published claude-approved for head/);

  // A person's approval stands on its own, on an external PR as well.
  assert.equal(await approvalHasAReviewRun(forged, core, "o", "r", 7, PR, "APPROVED"), true);
  const external = { ...PR, author_association: "NONE" };
  assert.equal(await approvalHasAReviewRun(forged, core, "o", "r", 7, external, null), true);
});
