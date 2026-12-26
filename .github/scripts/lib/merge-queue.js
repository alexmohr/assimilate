// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// What sync-pr-labels.js, which puts pull requests into the merge queue, and
// merge-queue.js, which works through it, have to agree on.

const { latestRunPerName } = require("./wait-for-check");

/** A pull request is in the queue while it carries this label. */
const MERGE_QUEUE_LABEL = Object.freeze({
  name: "merge queue",
  color: "5319e7",
  description: "Waiting to be tested on top of the current main and merged. Remove it to leave the queue.",
});

/** The failed check that says the queue gave up on a commit. */
const QUEUE_CHECK_NAME = "Merge Queue";

/** The `repository_dispatch` type that starts merge-queue.yml. */
const QUEUE_EVENT = "merge-queue";

/** Who GitHub says acted when a workflow used its own GITHUB_TOKEN. */
const AUTOMATION_LOGIN = "github-actions[bot]";

const LABEL_EVENTS = new Set(["labeled", "unlabeled"]);
const LABEL_ADDED = "labeled";

/**
 * The last time the queue label was added or removed, as
 * `{ added, login, at }`, or null.
 */
async function lastQueueLabelChange(github, owner, repo, prNumber) {
  const events = await github.paginate(github.rest.issues.listEvents, {
    owner,
    repo,
    issue_number: prNumber,
    per_page: 100,
  });
  const latest = events
    .filter((e) => LABEL_EVENTS.has(e.event) && e.label?.name === MERGE_QUEUE_LABEL.name)
    .sort((a, b) => a.id - b.id)
    .at(-1);
  if (!latest) return null;
  return {
    added: latest.event === LABEL_ADDED,
    login: latest.actor?.login ?? null,
    at: Date.parse(latest.created_at),
  };
}

/** Whether the queue already gave up on exactly this commit. */
async function queueGaveUpOn(github, owner, repo, headSha) {
  const runs = await github.paginate(github.rest.checks.listForRef, {
    owner,
    repo,
    ref: headSha,
    check_name: QUEUE_CHECK_NAME,
    per_page: 100,
  });
  return latestRunPerName(runs).some((run) => run.conclusion === "failure");
}

module.exports = {
  AUTOMATION_LOGIN,
  MERGE_QUEUE_LABEL,
  QUEUE_CHECK_NAME,
  QUEUE_EVENT,
  lastQueueLabelChange,
  queueGaveUpOn,
};
