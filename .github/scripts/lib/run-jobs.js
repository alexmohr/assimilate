// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/** The jobs of the latest attempt of the workflow run that `context` is about. */
async function latestJobs({ github, context }) {
  return github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    ...context.repo,
    run_id: context.payload.workflow_run.id,
    filter: "latest",
    per_page: 100,
  });
}

module.exports = { latestJobs };
