// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Resolve the pull request behind a `workflow_run` of pr-event.yml.
//
// GitHub blocks `pull_request_target` in public repositories by default, so
// the privileged PR workflows (duplicate-code-check.yml,
// pr-status-labels.yml, claude-review.yml) chain off pr-event.yml instead:
// that workflow runs on plain `pull_request` with no permissions at all and
// only records which PR changed and how, as a small `pr-event` artifact. The
// privileged workflow then runs from the default branch via `workflow_run`.
//
// Everything in that artifact is written by a workflow the PR itself can
// edit, so none of it is trusted as-is:
// - the PR number must name an open PR in this repository whose head is the
//   exact commit GitHub ran pr-event.yml on (`workflow_run.head_sha`, set by
//   GitHub, not by the PR) - otherwise a PR could point the privileged
//   workflow at someone else's PR;
// - the action must be one pr-event.yml subscribes to;
// - a label is only reported as `labelPresent` from the PR's live labels,
//   never from the artifact, so a PR cannot fake "a maintainer just added
//   `needs review`".
// Draft state, head repository and head sha always come from the API.

const fs = require("node:fs");
const path = require("node:path");

const ARTIFACT_NAME = "pr-event";
const EVENT_FILE = "event.json";
const MAX_EVENT_BYTES = 4096;

const PR_EVENT_ACTIONS = Object.freeze({
  OPENED: "opened",
  REOPENED: "reopened",
  SYNCHRONIZE: "synchronize",
  READY_FOR_REVIEW: "ready_for_review",
  LABELED: "labeled",
  UNLABELED: "unlabeled",
});
const KNOWN_ACTIONS = new Set(Object.values(PR_EVENT_ACTIONS));
const LABEL_ACTIONS = new Set([PR_EVENT_ACTIONS.LABELED, PR_EVENT_ACTIONS.UNLABELED]);

/**
 * Validate the artifact's JSON. Returns { number, action, label } or throws.
 * `label` is null unless the action is labeled/unlabeled.
 */
function parseEvent(text) {
  if (typeof text !== "string" || Buffer.byteLength(text, "utf-8") > MAX_EVENT_BYTES) {
    throw new Error(`${EVENT_FILE} is missing or larger than ${MAX_EVENT_BYTES} bytes`);
  }
  let raw;
  try {
    raw = JSON.parse(text);
  } catch (e) {
    throw new Error(`${EVENT_FILE} is not valid JSON: ${e.message}`);
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error(`${EVENT_FILE} must be a JSON object`);
  }
  const { number, action, label } = raw;
  if (!Number.isSafeInteger(number) || number < 1) {
    throw new Error(`${EVENT_FILE} has no valid PR number`);
  }
  if (!KNOWN_ACTIONS.has(action)) {
    throw new Error(`${EVENT_FILE} has an unknown action`);
  }
  if (LABEL_ACTIONS.has(action)) {
    if (typeof label !== "string" || label === "" || label.length > 100) {
      throw new Error(`${EVENT_FILE} has a ${action} action without a valid label`);
    }
    return { number, action, label };
  }
  return { number, action, label: null };
}

/** Where .github/actions/download-pr-event puts the artifact's file. */
function downloadedEventPath() {
  return path.join(process.env.GITHUB_WORKSPACE, ARTIFACT_NAME, EVENT_FILE);
}

/**
 * Read and verify the downloaded artifact for the current `workflow_run`.
 *
 * Returns null (after logging why) when there is nothing to act on: the run
 * did not succeed, the artifact is absent, or the PR has moved on to a newer
 * commit (that commit's own pr-event run will handle it). Throws when the
 * artifact names a PR it does not belong to.
 *
 * On success returns { number, action, label, labelPresent, pr }, where `pr`
 * is the live pulls.get response.
 */
async function resolvePrEvent({ github, context, core, eventPath = downloadedEventPath() }) {
  const run = context.payload.workflow_run;
  if (!run || run.event !== "pull_request") {
    core.info("Not a workflow_run of a pull_request-triggered workflow - nothing to do.");
    return null;
  }
  if (run.conclusion !== "success") {
    core.info(`pr-event run concluded ${run.conclusion} - nothing to do.`);
    return null;
  }
  let text;
  try {
    text = fs.readFileSync(eventPath, "utf-8");
  } catch {
    core.warning(`No ${ARTIFACT_NAME} artifact on run ${run.id} - nothing to do.`);
    return null;
  }
  const event = parseEvent(text);
  const { owner, repo } = context.repo;
  const { data: pr } = await github.rest.pulls.get({ owner, repo, pull_number: event.number });
  if (pr.base.repo.full_name.toLowerCase() !== `${owner}/${repo}`.toLowerCase()) {
    throw new Error(`PR #${event.number} does not target ${owner}/${repo}`);
  }
  if (pr.head.sha !== run.head_sha) {
    // A newer push moved the head on: either a genuine race, or an artifact
    // naming a different PR. Both mean this run has nothing to act on, and
    // the newer commit's own pr-event run covers the PR.
    core.info(
      `PR #${event.number} head is ${pr.head.sha}, not the run's ${run.head_sha} - skipping.`,
    );
    return null;
  }
  if (pr.state !== "open") {
    core.info(`PR #${event.number} is ${pr.state} - nothing to do.`);
    return null;
  }
  const labelPresent =
    event.label !== null && (pr.labels || []).some((l) => l && l.name === event.label);
  return { ...event, labelPresent, pr };
}

module.exports = {
  ARTIFACT_NAME,
  EVENT_FILE,
  PR_EVENT_ACTIONS,
  parseEvent,
  resolvePrEvent,
};
