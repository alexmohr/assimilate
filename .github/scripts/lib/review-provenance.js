// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Whether an automated verdict really came from a review run for its PR.
//
// The `claude-approved` label and the review it comes with are written as
// `github-actions[bot]`, an identity every workflow of this repository shares:
// a leaked GITHUB_TOKEN could write both on any PR (#1122). What such a token
// cannot do is add an artifact to a workflow run - that takes the runner's own
// credential. So the review workflow uploads one after publishing a verdict,
// named after the verdict, the PR and the commit, and auto-merge asks for it.

// The workflow, and the events that make it run the default branch's version
// of itself. A run on `pull_request` would be the PR's own version.
const REVIEW_WORKFLOW_PATH = ".github/workflows/claude-review.yml";
const TRUSTED_EVENTS = new Set(["workflow_run", "issue_comment", "repository_dispatch"]);

function verdictArtifactName(label, prNumber, headSha) {
  return `${label}-pr-${prNumber}-${headSha}`;
}

// Whether a review run published the verdict `label` for this PR and commit.
async function verdictCameFromReviewRun(github, owner, repo, label, prNumber, headSha) {
  const artifacts = await github.paginate(github.rest.actions.listArtifactsForRepo, {
    owner,
    repo,
    name: verdictArtifactName(label, prNumber, headSha),
    per_page: 100,
  });
  for (const { workflow_run: source } of artifacts) {
    if (!source) continue;
    const { data: run } = await github.rest.actions.getWorkflowRun({ owner, repo, run_id: source.id });
    // GitHub may append the ref the workflow file was read from.
    const [workflowPath] = run.path.split("@");
    if (workflowPath === REVIEW_WORKFLOW_PATH && TRUSTED_EVENTS.has(run.event)) return true;
  }
  return false;
}

module.exports = { verdictArtifactName, verdictCameFromReviewRun };
