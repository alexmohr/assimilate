// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Cancels the CI runs of older `main` commits once a newer commit has its own.
// Every merge starts a full run, so a few merges in a row would hold the
// runners for hours with runs whose result the newest one makes obsolete.
//
// ci.yml's concurrency group cannot do this: it would also stop a run that is
// publishing, and one whose coverage an open pull request is still compared
// against (see lib/coverage-baseline.js). Those two are left to finish.

const { COVERAGE_ARTIFACT, RunEvent, hasCoverageArtifact } = require("./lib/coverage-baseline.js");

const CI_WORKFLOW = "ci.yml";

const RUN_STATUS = Object.freeze({ COMPLETED: "completed", IN_PROGRESS: "in_progress" });

/** What GitHub answers when the run finished before it could be cancelled. */
const HTTP_CONFLICT = 409;

/**
 * The jobs of the workflows that publish a nightly, which GitHub lists as
 * "Nightly <...> / <job>".
 */
const PUBLISHING_JOB = /^Nightly [^/]+ \/ /;

/**
 * A pull request's run records no time for the `main` commit it merged onto,
 * only its own start. Around a push either commit may be the one.
 */
const BASE_SLACK_MS = 2 * 60 * 1000;

/**
 * True while a run publishes. What it published before is complete, and the
 * newest run publishes all of it again.
 */
function isPublishing(jobs) {
  return jobs.some(
    (job) => PUBLISHING_JOB.test(job.name) && job.status === RUN_STATUS.IN_PROGRESS,
  );
}

/**
 * True when a pull request run that started at one of `startTimes` may have
 * merged onto the commit of `run`, which was `main` until `next` started.
 */
function mayBeBase(run, next, startTimes) {
  const from = Date.parse(run.created_at) - BASE_SLACK_MS;
  const until = Date.parse(next.created_at) + BASE_SLACK_MS;
  return startTimes.some((time) => time >= from && time <= until);
}

/** When the CI runs of the open pull requests' current commits started. */
async function pullRequestStartTimes({ github, owner, repo, branch }) {
  const pulls = await github.paginate(github.rest.pulls.list, {
    owner,
    repo,
    base: branch,
    state: "open",
    per_page: 100,
  });
  const times = [];
  for (const pull of pulls) {
    const { data } = await github.rest.actions.listWorkflowRuns({
      owner,
      repo,
      workflow_id: CI_WORKFLOW,
      event: "pull_request",
      head_sha: pull.head.sha,
    });
    times.push(...data.workflow_runs.map((run) => Date.parse(run.created_at)));
  }
  return times;
}

/** Why `run` has to finish although `next` came after it, or null. */
async function reasonToKeep({ github, owner, repo, run, next, startTimes }) {
  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    owner,
    repo,
    run_id: run.id,
    filter: "latest",
    per_page: 100,
  });
  if (isPublishing(jobs)) return "it is publishing";
  if (
    mayBeBase(run, next, startTimes) &&
    !(await hasCoverageArtifact(github, owner, repo, run.id))
  ) {
    return `an open pull request needs its ${COVERAGE_ARTIFACT} artifact`;
  }
  return null;
}

async function cancel({ github, core, owner, repo, run }) {
  try {
    await github.rest.actions.cancelWorkflowRun({ owner, repo, run_id: run.id });
    core.info(`Cancelled run ${run.id} (${run.head_sha}).`);
  } catch (err) {
    if (err.status !== HTTP_CONFLICT) throw err;
    core.info(`Run ${run.id} finished before it could be cancelled.`);
  }
}

async function main({ github, context, core }) {
  const { owner, repo } = context.repo;
  const branch = context.payload.repository.default_branch;
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner,
    repo,
    workflow_id: CI_WORKFLOW,
    branch,
    event: RunEvent.PUSH,
    per_page: 100,
  });
  const runs = [...data.workflow_runs].sort((a, b) => b.run_number - a.run_number);
  // Each older run with the one that replaced its commit as `main`.
  const superseded = runs
    .slice(1)
    .map((run, index) => ({ run, next: runs[index] }))
    .filter(({ run }) => run.status !== RUN_STATUS.COMPLETED);
  if (superseded.length === 0) {
    core.info("No older run is unfinished.");
    return;
  }
  const startTimes = await pullRequestStartTimes({ github, owner, repo, branch });
  for (const { run, next } of superseded) {
    const reason = await reasonToKeep({ github, owner, repo, run, next, startTimes });
    if (reason) {
      core.info(`Kept run ${run.id} (${run.head_sha}): ${reason}.`);
    } else {
      await cancel({ github, core, owner, repo, run });
    }
  }
}

module.exports = { isPublishing, mayBeBase, main, BASE_SLACK_MS };
