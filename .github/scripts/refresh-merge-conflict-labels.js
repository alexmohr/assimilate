// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Corrects the `merge conflict` label of every open PR. A merge into `main`
// can make any other PR conflict, or stop conflicting, without an event on
// that PR, so sync-pr-labels.js alone would not notice. Run by
// merge-conflict-labels.yml.

const { STATUS_LABELS, setMergeConflictLabel } = require("./sync-pr-labels");
const { MERGEABILITY, resolveMergeability } = require("./lib/mergeability");

module.exports = async ({ github, context, core }) => {
  const { owner, repo } = context.repo;
  const open = await github.paginate(github.rest.pulls.list, {
    owner,
    repo,
    state: "open",
    per_page: 100,
  });
  const results = await resolveMergeability(
    github,
    owner,
    repo,
    open.map((pr) => pr.number),
  );

  const failed = [];
  for (const [number, { pr, mergeability }] of results) {
    if (pr.state === "closed") continue;
    if (mergeability === MERGEABILITY.UNKNOWN) {
      core.warning(`PR #${number}: GitHub has not said whether it conflicts - label left as it is.`);
      continue;
    }
    const conflicting = mergeability === MERGEABILITY.CONFLICTING;
    const labels = pr.labels.map((l) => l.name);
    if (labels.includes(STATUS_LABELS.MERGE_CONFLICT.name) === conflicting) continue;

    try {
      // The other status labels and "PR Merge Gate" depend on the conflict
      // too, so pr-status-labels.yml syncs the PR in full. It skips drafts.
      // Requested before the label changes: if this fails, the label is still
      // wrong and the next refresh tries both again.
      if (!pr.draft) {
        await github.rest.repos.createDispatchEvent({
          owner,
          repo,
          event_type: "precheck-complete",
          client_payload: { pr_number: number },
        });
      }
      await setMergeConflictLabel(github, owner, repo, number, conflicting, labels);
      core.info(`PR #${number}: ${mergeability} - label corrected.`);
    } catch (err) {
      core.warning(`PR #${number}: could not correct the label: ${err.message}`);
      failed.push(`#${number}`);
    }
  }
  if (failed.length > 0) {
    core.setFailed(`Could not correct the merge conflict label of ${failed.join(", ")}.`);
  }
};
