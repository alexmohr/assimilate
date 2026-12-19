// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides whether a failed CI run only failed because GitHub never handed a
// job a runner ("The job was not acquired by Runner of type hosted even after
// multiple attempts", seen when macOS capacity is short). Such a job is
// cancelled without ever starting: it has no steps and no runner name. When
// that is the only thing wrong, re-running the failed jobs is safe and fixes
// the run; any job that actually ran and failed is a real failure and is
// never re-run here.

/** The most attempts (the first run included) a run may reach by re-running. */
const MAX_ATTEMPTS = 3;

const JOB_CONCLUSIONS = Object.freeze({
  SUCCESS: "success",
  SKIPPED: "skipped",
  NEUTRAL: "neutral",
  CANCELLED: "cancelled",
});

const PASSING = new Set([JOB_CONCLUSIONS.SUCCESS, JOB_CONCLUSIONS.SKIPPED, JOB_CONCLUSIONS.NEUTRAL]);

/** True for a job that was cancelled before any runner picked it up. */
function isUnacquired(job) {
  return job.conclusion === JOB_CONCLUSIONS.CANCELLED && (job.steps ?? []).length === 0 && !job.runner_name;
}

/**
 * Whether `jobs` of a run on attempt `runAttempt` should be re-run: at least
 * one job never got a runner, no other job failed, and the attempt cap is not
 * reached.
 */
function shouldRerun(jobs, runAttempt, maxAttempts = MAX_ATTEMPTS) {
  if (runAttempt >= maxAttempts) return false;
  const bad = jobs.filter((job) => !PASSING.has(job.conclusion));
  return bad.length > 0 && bad.every(isUnacquired);
}

async function main({ github, context, core }) {
  const run = context.payload.workflow_run;
  const { owner, repo } = context.repo;
  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    owner,
    repo,
    run_id: run.id,
    filter: "latest",
    per_page: 100,
  });
  if (!shouldRerun(jobs, run.run_attempt)) {
    core.info(`Run ${run.id} (attempt ${run.run_attempt}) is not eligible for an automatic re-run.`);
    return;
  }
  core.info(`Re-running failed jobs of run ${run.id}: no runner was acquired for them.`);
  await github.rest.actions.reRunWorkflowFailedJobs({ owner, repo, run_id: run.id });
}

module.exports = { shouldRerun, isUnacquired, main, MAX_ATTEMPTS };
