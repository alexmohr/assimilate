// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Asks GitHub whether pull requests conflict with their base branch.
//
// GitHub computes this in the background: after a push to the PR or to its
// base branch the answer is missing, and the first request for the PR is what
// starts the computation. So an unanswered PR is asked again for a while, and
// one that stays unanswered is reported as UNKNOWN, never as mergeable.

const MERGEABILITY = Object.freeze({
  MERGEABLE: "mergeable",
  CONFLICTING: "conflicting",
  UNKNOWN: "unknown",
});

const MAX_ATTEMPTS = 6;
const RETRY_DELAY_MS = 5000;

// `mergeable` rather than `mergeable_state`: the state has room for one reason
// only, and reports "draft" for a draft whether or not it conflicts.
function mergeabilityOf(pr) {
  if (pr.mergeable === true) return MERGEABILITY.MERGEABLE;
  if (pr.mergeable === false) return MERGEABILITY.CONFLICTING;
  return MERGEABILITY.UNKNOWN;
}

/**
 * Returns a Map from PR number to { pr, mergeability }, `pr` being the newest
 * pulls.get response. All PRs are asked before any is asked again, so the
 * waiting time does not grow with their number. A closed PR never gets an
 * answer and is not waited for.
 */
async function resolveMergeability(github, owner, repo, prNumbers) {
  const results = new Map();
  let open = prNumbers;
  for (let attempt = 1; open.length > 0 && attempt <= MAX_ATTEMPTS; attempt++) {
    if (attempt > 1) await new Promise((resolve) => setTimeout(resolve, RETRY_DELAY_MS));
    const unanswered = [];
    for (const number of open) {
      const { data: pr } = await github.rest.pulls.get({ owner, repo, pull_number: number });
      const mergeability = mergeabilityOf(pr);
      results.set(number, { pr, mergeability });
      if (mergeability === MERGEABILITY.UNKNOWN && pr.state !== "closed") unanswered.push(number);
    }
    open = unanswered;
  }
  return results;
}

module.exports = { MERGEABILITY, MAX_ATTEMPTS, resolveMergeability };
