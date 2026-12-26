// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Deterministic gate for whether a Claude review turn is worth spending.
// Runs no analysis of its own - every pre-flight stage (coverage-diff-
// check.yml, duplicate-code-check.yml, CI's own jobs, ...) owns its check
// entirely and reports a GitHub check run on the commit. This script only:
//
// 1. Forces a fresh, code-only label sync (never re-derived by an LLM - see
//    skills/review/SKILL.md) so "ci failing" / "merge conflict" reflect the
//    current commit, and exits immediately if either is set - a known-bad
//    signal that already exists needs no further waiting.
// 2. Exits if CI has not finished on the commit. This job holds a runner
//    that CI may be queued for, and it is started again once CI is done:
//    by CI's completion, or by the "needs review" label that follows it.
//    A review asked for by hand waits instead, since nothing repeats it.
// 3. Otherwise, waits for every *other* check run on the commit to reach a
//    conclusion (lib/wait-for-check.js), up to four hours, and decides from
//    the actual results - not a fixed list of named checks, so any new
//    pre-flight stage added to the pipeline later is covered automatically
//    with no change needed here. Nothing is ever triggered from this
//    script, and no result is ever read from a label that might still be
//    in flight - only what GitHub itself reports as "completed" is
//    trusted. This is what fully closes the race a label-trusting or
//    inline-re-run approach would have: coverage-diff-check.yml and this
//    workflow trigger on the identical "CI completed" event with no
//    ordering guarantee, so anything short of waiting for an authoritative,
//    already-finished conclusion could gate Claude on stale or incomplete
//    data.
//
// Sets the run_claude output the workflow uses to decide whether to invoke
// claude-code-action.

const syncLabels = require("./sync-pr-labels");
const { waitForAllChecks } = require("./lib/wait-for-check");
const { QUEUE_CHECK_NAME } = require("./lib/merge-queue");

// How long to wait for the other checks. Hosted macOS runners are often
// short, and a macOS job can sit queued for over an hour before it starts;
// the review job's timeout-minutes in claude-review.yml stays above this.
const CHECKS_WAIT_MS = 4 * 60 * 60 * 1000;

// Excluded from the "wait for everything" gate below because waiting on
// them would either deadlock or be circular:
// - "Check if a review is actually needed" / "Review PR" / "Re-sync labels
//   after review" are this exact workflow's own jobs (the gate job that
//   already ran, the job this script is running inside right now, and the
//   job that `needs` it) - waiting on the second would wait on itself
//   forever, and the third cannot start until this one has finished.
// - GATE_CHECK_NAME ("PR Merge Gate") is a derived, point-in-time check:
//   this script's own syncLabels() call above republishes it right before
//   the wait starts, so the fresh run only reflects the deterministic gates
//   (CI, coverage-diff, duplicate-code, ...) as of that instant - almost
//   certainly still pending, since those checks haven't necessarily
//   finished yet. Every sync publishes a brand-new check run rather than
//   updating one in place, so this snapshot never changes to "success" on
//   its own. Waiting on it would make run_claude permanently false.
// - QUEUE_CHECK_NAME ("Merge Queue") only appears when the merge queue gave up
//   on this commit, which is no reason not to review it again.
const SELF_CHECK_NAMES = [
  "Check if a review is actually needed",
  "Review PR",
  "Re-sync labels after review",
  syncLabels.GATE_CHECK_NAME,
  QUEUE_CHECK_NAME,
];

module.exports = async ({ github, context, core, prNumber, headSha, force }) => {
  const owner = context.repo.owner;
  const repo = context.repo.repo;

  // Force a fresh, code-only label sync before deciding anything -
  // guarantees "ci failing" / "merge conflict" reflect the current commit
  // even if the general-purpose sync workflow hasn't run yet.
  //
  // Deliberately NOT passing selfCheckNames here, unlike the "Re-sync labels
  // after review" job in claude-review.yml: this call happens
  // *before* Claude has done any review work at all - "Review PR" (this
  // exact job) is correctly still pending from the ready-to-merge
  // completeness check's point of view, and excluding it here caused #350
  // to get ready to merge published the instant this job started, before
  // Claude had even begun. Only exclude "Review PR" from that check once
  // Claude's actual review work is done and only the job's own bookkeeping
  // is left, which is what the later call is for.
  //
  // autoMergeEnabled is pinned off explicitly rather than left to the
  // parameter's own fail-closed default (see sync-pr-labels.js): this call
  // exists only to refresh the labels this gate is about to read, and merging
  // from inside the pre-review gate would mean merging *before* the review it
  // gates has run. Not passing it happens to be safe today only because the
  // "Review PR" job's own check run is still pending here, which keeps the
  // completeness check false and so keeps `ready to merge` unreachable
  // through this call - incidental to unrelated logic, and not something a
  // future refactor of that check should be able to quietly undo.
  await syncLabels({ github, context, core, prNumber, autoMergeEnabled: false });

  const { data: pr } = await github.rest.pulls.get({ owner, repo, pull_number: prNumber });
  const labels = pr.labels.map((l) => l.name);

  if (labels.includes(syncLabels.STATUS_LABELS.CI_FAILING.name)) {
    core.info(`PR #${prNumber}: CI is failing - not running Claude.`);
    core.setOutput("run_claude", "false");
    return;
  }
  if (labels.includes(syncLabels.STATUS_LABELS.MERGE_CONFLICT.name)) {
    core.info(`PR #${prNumber}: has merge conflicts - not running Claude.`);
    core.setOutput("run_claude", "false");
    return;
  }

  // claude-approved / claude-changes-requested only exist for the current
  // commit - sync-pr-labels.js clears them on every push - so their
  // presence alone means this exact commit already has a Claude verdict.
  const alreadyReviewed =
    labels.includes(syncLabels.REVIEW_VERDICT_LABELS.APPROVED.name) ||
    labels.includes(syncLabels.REVIEW_VERDICT_LABELS.CHANGES_REQUESTED.name);
  if (!force && alreadyReviewed) {
    core.info(`PR #${prNumber}: already has a Claude verdict for this commit - skipping.`);
    core.setOutput("run_claude", "false");
    return;
  }

  // Only CI, not the checks that follow it: some reviews are started by CI's
  // completion itself, while the coverage check still runs, and nothing would
  // start those again.
  if (!force && (await syncLabels.resolveCiConclusion(github, owner, repo, headSha)) === null) {
    core.info(`PR #${prNumber}: CI has not finished - not running Claude until it has.`);
    core.setOutput("run_claude", "false");
    return;
  }

  const result = await waitForAllChecks(github, core, {
    owner,
    repo,
    ref: headSha,
    excludeNames: SELF_CHECK_NAMES,
    timeoutMs: CHECKS_WAIT_MS,
  });

  if (!result.completed) {
    core.warning(
      `PR #${prNumber}: not all checks completed within the wait window (still pending: ` +
        `${result.pending.join(", ")}) - not running Claude.`,
    );
    core.setOutput("run_claude", "false");
    return;
  }

  if (!result.ok) {
    core.info(`PR #${prNumber}: check(s) failed (${result.failed.join(", ")}) - not running Claude.`);
    core.setOutput("run_claude", "false");
    return;
  }

  core.info(`PR #${prNumber}: all checks passed - running Claude.`);
  core.setOutput("run_claude", "true");
};

// Exported so the review workflow's test can check it against the job names
// the workflow actually declares.
module.exports.SELF_CHECK_NAMES = SELF_CHECK_NAMES;
