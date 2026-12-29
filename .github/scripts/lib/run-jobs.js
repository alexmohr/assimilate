// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/** The jobs of the latest attempt of `runId`, by default the workflow run that `context` is about. */
async function latestJobs({ github, context, runId = context.payload.workflow_run.id }) {
  return github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    ...context.repo,
    run_id: runId,
    filter: "latest",
    per_page: 100,
  });
}

module.exports = { latestJobs };
