// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides whether an open pull request still waits for the coverage of an older
// `main` run. Its Coverage Diff Check compares with the commit its CI merged
// onto (see coverage-baseline.js), so that run has to get as far as uploading
// its coverage although a newer commit has replaced it.

const { CI_WORKFLOW, hasCoverageArtifact } = require("./coverage-baseline.js");

const PULL_REQUEST_EVENT = "pull_request";

/**
 * A pull request's run records no time for the `main` commit it merged onto,
 * only its own start. Around a push either commit may be the one.
 */
const BASE_SLACK_MS = 2 * 60 * 1000;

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
      event: PULL_REQUEST_EVENT,
      head_sha: pull.head.sha,
    });
    times.push(...data.workflow_runs.map((run) => Date.parse(run.created_at)));
  }
  return times;
}

/**
 * True when an open pull request may be compared with `run` and `run` has not
 * uploaded its coverage. `next` is the run of the commit that came after it.
 */
async function stillNeedsCoverage({ github, owner, repo, run, next, startTimes }) {
  return (
    mayBeBase(run, next, startTimes) && !(await hasCoverageArtifact(github, owner, repo, run.id))
  );
}

module.exports = {
  BASE_SLACK_MS,
  PULL_REQUEST_EVENT,
  mayBeBase,
  pullRequestStartTimes,
  stillNeedsCoverage,
};
