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

/** Repeats the check of `pull` if it waited. `finished` are the finished runs, newest first. */
async function repeatIfWaiting({ github, core, owner, repo, finished, pull }) {
  const { sha } = pull.head;
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner,
    repo,
    workflow_id: CI_WORKFLOW,
    event: PULL_REQUEST_EVENT,
    head_sha: sha,
  });
  const names = new Set(data.workflow_runs.map((run) => runName(run.id)));
  const check = finished.find((run) => names.has(run.display_title));
  if (!check || (await hasCheck({ github, owner, repo, sha }))) return;
  core.info(`Repeating the coverage check of #${pull.number} (run ${check.id}).`);
  await github.rest.actions.reRunWorkflow({ owner, repo, run_id: check.id });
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
      await repeatIfWaiting({ github, core, owner, repo, finished, pull });
    } catch (err) {
      core.warning(`The coverage check of #${pull.number} was not repeated: ${err.message}`);
    }
  }
}

module.exports = { main, runName, CHECK_NAME };
