// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Repeats the Coverage Diff Checks that waited for `main`. A pull request's CI
// can finish before `main`'s own run for the commit it merged onto has
// coverage. coverage-diff-check.yml then ends without publishing its check (see
// awaitedBaseRun in lib/coverage-baseline.js), and nothing else would start it
// again. Run once `main` has uploaded coverage, and when a run of `main` ends.

const { CI_WORKFLOW } = require("./lib/coverage-baseline.js");
const { PULL_REQUEST_EVENT } = require("./lib/coverage-need.js");
const { latestJobs } = require("./lib/run-jobs.js");

const COVERAGE_DIFF_WORKFLOW = "coverage-diff-check.yml";
// The step of that workflow that runs only when the check waits.
const WAITING_STEP = "Wait for the coverage of main";

/** The `run-name` of coverage-diff-check.yml for the CI run `ciRunId`. */
function runName(ciRunId) {
  return `Coverage diff of CI run ${ciRunId}`;
}

/**
 * Whether the run `runId` of coverage-diff-check.yml waited. One that failed
 * publishes no check either, but must stay failed instead of being repeated
 * again and again.
 */
async function hasWaited({ github, context, runId }) {
  const jobs = await latestJobs({ github, context, runId });
  return jobs.some((job) => job.steps.some((step) => step.name === WAITING_STEP && step.conclusion === "success"));
}

/** Repeats the check of `pull` if it waited. `finished` are the finished runs, newest first. */
async function repeatIfWaiting({ github, context, core, finished, pull }) {
  const { data } = await github.rest.actions.listWorkflowRuns({
    ...context.repo,
    workflow_id: CI_WORKFLOW,
    event: PULL_REQUEST_EVENT,
    head_sha: pull.head.sha,
  });
  const names = new Set(data.workflow_runs.map((run) => runName(run.id)));
  const check = finished.find((run) => names.has(run.display_title));
  if (!check || !(await hasWaited({ github, context, runId: check.id }))) return;
  core.info(`Repeating the coverage check of #${pull.number} (run ${check.id}).`);
  await github.rest.actions.reRunWorkflow({ ...context.repo, run_id: check.id });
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
  const finished = data.workflow_runs
    .filter((run) => run.status === "completed")
    .sort((a, b) => b.id - a.id);
  const pulls = await github.paginate(github.rest.pulls.list, {
    owner,
    repo,
    base: context.payload.repository.default_branch,
    state: "open",
    per_page: 100,
  });
  for (const pull of pulls) {
    // GitHub refuses a re-run that another run of this script just started.
    // The other pull requests must not go on waiting because of one.
    try {
      await repeatIfWaiting({ github, context, core, finished, pull });
    } catch (err) {
      core.warning(`The coverage check of #${pull.number} was not repeated: ${err.message}`);
    }
  }
}

module.exports = { main, runName, WAITING_STEP };
