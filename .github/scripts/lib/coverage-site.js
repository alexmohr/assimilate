// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Finds the CI run whose coverage report the docs site publishes under
// /coverage/ (see .github/workflows/pages.yml): the newest run of ci.yml for
// a push to the default branch that still has its `coverage-site` artifact.
//
// pages.yml deploys on documentation pushes as well as after CI, so it always
// looks up the newest report rather than the triggering run's: a docs-only
// deploy keeps the coverage pages of the last measured commit.

const { RunEvent, newestFirst } = require("./coverage-baseline");

const ARTIFACT_NAME = "coverage-site";
const CI_WORKFLOW_PATH = ".github/workflows/ci.yml";

// Only a push run of ci.yml on the default branch of this repository
// publishes: an artifact of the same name from a pull request (a fork can
// name its branch `main` too, and a PR can change ci.yml) never reaches the
// site.
async function latestCoverageSiteRun(github, owner, repo, defaultBranch) {
  const { data } = await github.rest.actions.listArtifactsForRepo({
    owner,
    repo,
    name: ARTIFACT_NAME,
    per_page: 100,
  });
  const candidates = newestFirst(data.artifacts).filter(
    (artifact) =>
      !artifact.expired &&
      artifact.workflow_run &&
      artifact.workflow_run.head_branch === defaultBranch &&
      artifact.workflow_run.head_repository_id === artifact.workflow_run.repository_id,
  );
  for (const artifact of candidates) {
    const { data: run } = await github.rest.actions.getWorkflowRun({
      owner,
      repo,
      run_id: artifact.workflow_run.id,
    });
    if (run.event === RunEvent.PUSH && run.head_branch === defaultBranch && run.path === CI_WORKFLOW_PATH) {
      return run.id;
    }
  }
  return null;
}

module.exports = { ARTIFACT_NAME, latestCoverageSiteRun };
