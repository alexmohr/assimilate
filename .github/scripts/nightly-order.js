// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides whether a CI run on `main` may still move a nightly tag. Every push
// to `main` publishes, but the runs do not finish in the order of the pushes:
// one that waited for a runner, or was re-run later, would replace a newer
// nightly with an older build. Each publishing job asks right before it moves
// the tag, so re-running a single job asks again.

const PUSH_EVENT = "push";
const MAIN_BRANCH = "main";

const JOB_STATUS = Object.freeze({ IN_PROGRESS: "in_progress" });
const JOB_CONCLUSION = Object.freeze({ SUCCESS: "success" });

/**
 * True when `jobs` of a run show that it has started to publish: a job whose
 * name begins with `publisher` ("<job of ci.yml> / <job of the workflow it
 * calls>") runs or has passed. One that failed or was skipped does not count:
 * the older build is then still the newest there is.
 */
function hasPublished(jobs, publisher) {
  return jobs.some(
    (job) =>
      job.name.startsWith(publisher) &&
      (job.status === JOB_STATUS.IN_PROGRESS || job.conclusion === JOB_CONCLUSION.SUCCESS),
  );
}

/** The newest run after `run` that has published as `publisher`, or null. */
async function findNewerPublisher({ github, owner, repo, run, publisher }) {
  // Newest first, so the runs to look at are the ones before `run`. A re-run
  // keeps its run number.
  const pages = github.paginate.iterator(github.rest.actions.listWorkflowRuns, {
    owner,
    repo,
    workflow_id: run.workflow_id,
    branch: MAIN_BRANCH,
    event: PUSH_EVENT,
    per_page: 100,
  });
  for await (const { data } of pages) {
    for (const other of data) {
      if (other.run_number <= run.run_number) return null;
      const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
        owner,
        repo,
        run_id: other.id,
        filter: "latest",
        per_page: 100,
      });
      if (hasPublished(jobs, publisher)) return other;
    }
  }
  return null;
}

/** Sets the output `superseded` to whether a newer run published already. */
async function main({ github, context, core, publisher }) {
  const { owner, repo } = context.repo;
  const { data: run } = await github.rest.actions.getWorkflowRun({
    owner,
    repo,
    run_id: context.runId,
  });
  const newer = await findNewerPublisher({ github, owner, repo, run, publisher });
  if (newer) {
    core.notice(
      `Not published: run ${newer.id} already published the newer commit ${newer.head_sha}.`,
    );
  }
  core.setOutput("superseded", newer !== null);
}

module.exports = { hasPublished, findNewerPublisher, main };
