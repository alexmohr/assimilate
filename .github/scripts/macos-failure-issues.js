// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Opens an issue when a macOS job fails on `main`. Most pull requests don't
// start those jobs (see select-macos-jobs.js), so nobody would notice there.
// Per job:
// - failed: an issue labelled `macos failure` is opened; while it is open, a
//   later failure is added to it as a comment;
// - passed in the same or a newer run: the issue is closed.
// A job that never got a runner, or was cancelled, says nothing about the code
// and changes no issue. Nobody is assigned or mentioned. Run by
// macos-failure-issues.yml.

const { ensureLabelExists } = require("./lib/labels");
const { latestJobs } = require("./lib/run-jobs");

const LABEL = {
  name: "macos failure",
  color: "d93f0b",
  description: "A macOS job failed on main — opened and closed by macos-failure-issues.yml.",
};

const JobConclusion = Object.freeze({
  SUCCESS: "success",
  FAILURE: "failure",
  TIMED_OUT: "timed_out",
});
const FAILED = new Set([JobConclusion.FAILURE, JobConclusion.TIMED_OUT]);

// Kept in the issue: the job it is about and the newest run that counted. Runs
// on `main` can finish in another order than they started.
const MARKER = /<!-- macos-job="([^"]*)" run=(\d+) -->/;

function isMacosJob(job) {
  return (job.labels ?? []).some((label) => label.startsWith("macos"));
}

function failureText(job, run) {
  const steps = (job.steps ?? []).filter((step) => FAILED.has(step.conclusion));
  const where = steps.length > 0 ? ` in the step ${steps.map((s) => `"${s.name}"`).join(", ")}` : "";
  return `Failed${where} at commit ${run.head_sha}: [log of the job](${job.html_url}).`;
}

function issueBody(job, run) {
  return [
    `The macOS job **${job.name}** failed on \`main\`.`,
    "",
    failureText(job, run),
    "",
    "Pull requests start the macOS jobs only for macOS changes, so the cause can be in any commit",
    "since the job last passed on `main`. A pull request with the label `macos builds` runs them.",
    "",
    "This issue gets a comment for each further failure and is closed once the job passes on `main`.",
    "",
    marker(job.name, run.id),
  ].join("\n");
}

function marker(jobName, runId) {
  return `<!-- macos-job="${jobName}" run=${runId} -->`;
}

/** The newest issue of each job, as { issue, runId }. */
async function newestIssues({ github, owner, repo }) {
  const issues = await github.paginate(github.rest.issues.listForRepo, {
    owner,
    repo,
    labels: LABEL.name,
    state: "all",
    per_page: 100,
  });
  const byJob = new Map();
  for (const issue of issues.sort((a, b) => a.number - b.number)) {
    const [, jobName, runId] = issue.body?.match(MARKER) ?? [];
    if (jobName && !issue.pull_request) byJob.set(jobName, { issue, runId: Number(runId) });
  }
  return byJob;
}

/** Bring the issue of one finished job up to date; returns what was done. */
async function syncJob({ github, owner, repo, run }, job, known) {
  const failed = FAILED.has(job.conclusion);
  const open = known?.issue.state === "open";
  if (known && run.id < known.runId) return "unchanged: a newer run counts";
  if (!open) {
    if (!failed) return "passed";
    // A re-run repeats the jobs of the earlier attempt that it keeps.
    if (known?.runId === run.id) return "unchanged: already reported";
    const { data } = await github.rest.issues.create({
      owner,
      repo,
      title: `macOS job failed on main: ${job.name}`,
      body: issueBody(job, run),
      labels: [LABEL.name, "bug"],
    });
    return `opened #${data.number}`;
  }
  const target = { owner, repo, issue_number: known.issue.number };
  if (failed && known.runId === run.id) return "unchanged: already reported";
  await github.rest.issues.createComment({
    ...target,
    body: failed
      ? failureText(job, run)
      : `Closing: the job passed at commit ${run.head_sha}: [log of the job](${job.html_url}).`,
  });
  await github.rest.issues.update({
    ...target,
    body: known.issue.body.replace(MARKER, () => marker(job.name, run.id)),
    ...(failed ? {} : { state: "closed", state_reason: "completed" }),
  });
  return `${failed ? "commented on" : "closed"} #${known.issue.number}`;
}

async function main({ github, context, core }) {
  const run = context.payload.workflow_run;
  const { owner, repo } = context.repo;
  const jobs = await latestJobs({ github, context });
  const finished = jobs.filter(
    (job) =>
      isMacosJob(job) && (job.conclusion === JobConclusion.SUCCESS || FAILED.has(job.conclusion)),
  );
  if (finished.length === 0) {
    core.info(`No macOS job of run ${run.id} passed or failed.`);
    return;
  }
  await ensureLabelExists(github, owner, repo, LABEL);
  const issues = await newestIssues({ github, owner, repo });
  for (const job of finished) {
    const done = await syncJob({ github, owner, repo, run }, job, issues.get(job.name));
    core.info(`${job.name}: ${done}`);
  }
}

module.exports = { main, LABEL };
