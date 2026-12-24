// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides whether a failed CI run only failed because GitHub never handed a
// job a runner ("The job was not acquired by Runner of type hosted even after
// multiple attempts", seen when macOS capacity is short). Such a job is
// cancelled without ever starting: it has no steps and no runner name. When
// that is the only thing wrong, re-running the failed jobs is safe and fixes
// the run; any job that actually ran and failed is a real failure and is
// never re-run here.

const { RunEvent } = require("./lib/coverage-baseline.js");
const {
  PULL_REQUEST_EVENT,
  pullRequestStartTimes,
  stillNeedsCoverage,
} = require("./lib/coverage-need.js");

/** The most attempts (the first run included) a run may reach by re-running. */
const MAX_ATTEMPTS = 3;

/** The events whose runs a newer run on the same branch makes obsolete. */
const SUPERSEDED_BY_NEWER = new Set([PULL_REQUEST_EVENT, RunEvent.PUSH]);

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
 * True for a check that is not a job of the run at all. GitHub lists the
 * checks a workflow publishes itself, such as "PR Merge Gate" and "Coverage
 * Diff Check", among the jobs of the CI run on the same commit. The gate is
 * red or pending because CI is, so counting it would block every re-run. Only
 * a real job links to the run it belongs to.
 */
function isPublishedCheck(job) {
  return typeof job.html_url === "string" && !job.html_url.includes("/actions/runs/");
}

/**
 * The ci.yml job that only sums up other jobs. It fails when one of them never
 * got a runner; when one really failed, that job is in the list itself.
 */
const SUMMARY_JOB_NAME = "Platform jobs";

/**
 * Whether `jobs` of a run on attempt `runAttempt` should be re-run: at least
 * one job never got a runner, no other job failed, and the attempt cap is not
 * reached.
 */
function shouldRerun(jobs, runAttempt, maxAttempts = MAX_ATTEMPTS) {
  if (runAttempt >= maxAttempts) return false;
  const bad = jobs.filter(
    (job) =>
      !isPublishedCheck(job) && job.name !== SUMMARY_JOB_NAME && !PASSING.has(job.conclusion),
  );
  return bad.length > 0 && bad.every(isUnacquired);
}

/**
 * True when the pull request of `run`, or `main`, has a newer CI run.
 * Re-running the older one would waste runners on a commit nobody waits for. On
 * a pull request it would also cancel the newer run, which shares its
 * concurrency group (see ci.yml). An older run of `main` still counts as
 * current while an open pull request needs its coverage.
 */
async function isSuperseded({ github, owner, repo, run }) {
  if (!SUPERSEDED_BY_NEWER.has(run.event)) return false;
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner,
    repo,
    workflow_id: run.workflow_id,
    branch: run.head_branch,
    event: run.event,
    per_page: 100,
  });
  // Two forks can use the same branch name.
  const newer = data.workflow_runs
    .filter((other) => other.id > run.id && other.head_repository?.id === run.head_repository?.id)
    .sort((a, b) => a.id - b.id);
  if (newer.length === 0) return false;
  if (run.event !== RunEvent.PUSH) return true;
  const startTimes = await pullRequestStartTimes({ github, owner, repo, branch: run.head_branch });
  return !(await stillNeedsCoverage({ github, owner, repo, run, next: newer[0], startTimes }));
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
  if (await isSuperseded({ github, owner, repo, run })) {
    core.info(`Run ${run.id} is not re-run: ${run.head_branch} has a newer CI run.`);
    return;
  }
  core.info(`Re-running failed jobs of run ${run.id}: no runner was acquired for them.`);
  await github.rest.actions.reRunWorkflowFailedJobs({ owner, repo, run_id: run.id });
}

module.exports = { shouldRerun, isUnacquired, isPublishedCheck, main, MAX_ATTEMPTS, SUMMARY_JOB_NAME };
