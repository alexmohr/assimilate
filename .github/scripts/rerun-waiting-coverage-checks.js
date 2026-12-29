// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Repeats the Coverage Diff Checks that waited for `main`. A pull request's CI
// can finish before `main`'s own run for the commit it merged onto has
// coverage. coverage-diff-check.yml then ends without publishing its check (see
// awaitedBaseRun in lib/coverage-baseline.js), and nothing else would start it
// again. Run once `main` has uploaded coverage, and when a run of `main` ends.

const { CI_WORKFLOW } = require("./lib/coverage-baseline.js");
const { PULL_REQUEST_EVENT } = require("./lib/coverage-need.js");

const COVERAGE_DIFF_WORKFLOW = "coverage-diff-check.yml";
const CHECK_NAME = "Coverage Diff Check";

/** The `run-name` of coverage-diff-check.yml for the CI run `ciRunId`. */
function runName(ciRunId) {
  return `Coverage diff of CI run ${ciRunId}`;
}

async function hasCheck({ github, owner, repo, sha }) {
  const { data } = await github.rest.checks.listForRef({ owner, repo, ref: sha, check_name: CHECK_NAME });
  return data.total_count > 0;
}

async function main({ github, context, core }) {
  const { owner, repo } = context.repo;
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner,
    repo,
    workflow_id: COVERAGE_DIFF_WORKFLOW,
    per_page: 100,
  });
  // One that has not finished may still find the coverage by itself.
  const finished = new Map(
    data.workflow_runs
      .filter((run) => run.status === "completed")
      .map((run) => [run.display_title, run]),
  );
  const pulls = await github.paginate(github.rest.pulls.list, {
    owner,
    repo,
    base: context.payload.repository.default_branch,
    state: "open",
    per_page: 100,
  });
  for (const pull of pulls) {
    const { sha } = pull.head;
    const ci = await github.rest.actions.listWorkflowRuns({
      owner,
      repo,
      workflow_id: CI_WORKFLOW,
      event: PULL_REQUEST_EVENT,
      head_sha: sha,
    });
    const check = ci.data.workflow_runs.map((run) => finished.get(runName(run.id))).find(Boolean);
    if (!check || (await hasCheck({ github, owner, repo, sha }))) continue;
    core.info(`Repeating the coverage check of #${pull.number} (run ${check.id}).`);
    await github.rest.actions.reRunWorkflow({ owner, repo, run_id: check.id });
  }
}

module.exports = { main, runName, CHECK_NAME };
