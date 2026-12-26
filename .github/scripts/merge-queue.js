// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// The merge queue. GitHub's own is only available to organizations, so this
// does the same job for a repository a user account owns: it merges one pull
// request at a time, each only after CI passed on `main` plus that pull
// request. See "Merge queue" in docs/contributing/development.md.
//
// A test is a temporary branch, merge-queue/pr-<number>-<head>-<base>, on which
// CI is started with `workflow_dispatch`. The pull request's own branch is
// never touched, so its approval and checks stay valid. There is no other
// state: labels say what is queued, the branch says what is being tested.
// Every run of merge-queue.yml takes the queue as far as it can get and ends;
// it never waits for CI, whose completion starts the next run.
//
// `github` acts with the workflow's GITHUB_TOKEN. `writer` acts with
// MERGE_QUEUE_TOKEN: GitHub starts no workflows on `main` for a merge made
// with GITHUB_TOKEN, and refuses it changes to workflow files.

const sync = require("./sync-pr-labels");
const { ensureLabelExists } = require("./lib/labels");
const { latestRunPerName } = require("./lib/wait-for-check");
const { CI_WORKFLOW } = require("./lib/coverage-baseline");
const { PULL_REQUEST_EVENT } = require("./lib/coverage-need");
const { shouldRerun } = require("./rerun-unacquired-jobs");
const {
  MERGE_QUEUE_LABEL,
  QUEUE_CHECK_NAME,
  TRUSTED_AUTOMATION_LOGIN,
  lastQueueLabelChange,
} = require("./lib/merge-queue");

const TEST_BRANCH_PREFIX = "merge-queue/";
const TEST_BRANCH = /^merge-queue\/pr-(\d+)-([0-9a-f]{40})-([0-9a-f]{40})$/;

/** The workflows that have to pass on a test branch. */
const TEST_WORKFLOWS = Object.freeze([CI_WORKFLOW, "pre-commit.yaml"]);
const DISPATCH_EVENT = "workflow_dispatch";

// What the Screenshot capture job commits to `main` after a merge. No test
// result depends on it, so `main` moving by such a commit alone does not make
// a test start over.
const GENERATED_PATHS = [
  "docs/assets/screenshots/",
  "website/assets/shots/",
  "frontend/e2e/screenshot-fingerprints/",
];

/** GitHub lists at most this many files of a comparison. */
const MAX_COMPARED_FILES = 300;

/** How long a workflow that was started may take to show up. */
const START_GRACE_MS = 10 * 60 * 1000;

/** A test that takes longer than this has failed. */
const TEST_TIMEOUT_MS = 6 * 60 * 60 * 1000;

const VERDICT = Object.freeze({ WAITING: "waiting", LOST: "lost", FAILED: "failed", PASSED: "passed" });

/** The answers to a merge request that will not change by asking again. */
const MERGE_REFUSED = new Set([403, 405, 409, 422]);
const HTTP_CONFLICT = 409;
const HTTP_NO_CONTENT = 204;
const GONE = new Set([404, 422]);

function testBranchName({ number, headSha, baseSha }) {
  return `${TEST_BRANCH_PREFIX}pr-${number}-${headSha}-${baseSha}`;
}

/** The test a ref is about, or null for a branch this script did not make. */
function parseTest(ref) {
  const branch = ref.ref.replace(/^refs\/heads\//, "");
  const match = TEST_BRANCH.exec(branch);
  if (!match) return null;
  return { branch, number: Number(match[1]), headSha: match[2], baseSha: match[3], sha: ref.object.sha };
}

async function runningTests({ github, owner, repo }) {
  const refs = await github.paginate(github.rest.git.listMatchingRefs, {
    owner,
    repo,
    ref: `heads/${TEST_BRANCH_PREFIX}`,
    per_page: 100,
  });
  return refs.map(parseTest).filter(Boolean);
}

/** The queued pull requests, the one that has waited longest first. */
async function queuedEntries({ github, owner, repo, branch }) {
  const open = await github.paginate(github.rest.pulls.list, {
    owner,
    repo,
    base: branch,
    state: "open",
    per_page: 100,
  });
  const entries = [];
  for (const pr of open) {
    if (!pr.labels.some((label) => label.name === MERGE_QUEUE_LABEL.name)) continue;
    const queued = await lastQueueLabelChange(github, owner, repo, pr.number);
    if (queued?.added) entries.push({ number: pr.number, headSha: pr.head.sha, queued });
  }
  return entries.sort((a, b) => a.queued.at - b.queued.at || a.number - b.number);
}

async function gatePassed({ github, owner, repo }, headSha) {
  const runs = await github.paginate(github.rest.checks.listForRef, {
    owner,
    repo,
    ref: headSha,
    check_name: sync.GATE_CHECK_NAME,
    per_page: 100,
  });
  return latestRunPerName(runs).some((run) => run.conclusion === "success");
}

/**
 * Whether a person with write access queued the commit that is the head now.
 * The label carries no commit, so it has to be newer than the head's CI run,
 * whose time GitHub sets when the commit is pushed.
 */
async function queuedByPerson({ github, owner, repo }, { headSha, queued }) {
  if (!queued.login || queued.login === TRUSTED_AUTOMATION_LOGIN) return false;
  if (!(await sync.hasWriteAccess(github, owner, repo, queued.login))) return false;
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner,
    repo,
    workflow_id: CI_WORKFLOW,
    event: PULL_REQUEST_EVENT,
    head_sha: headSha,
  });
  const pushed = data.workflow_runs.map((run) => Date.parse(run.created_at));
  return pushed.length > 0 && queued.at > Math.max(...pushed);
}

/**
 * Why the queue may not merge `entry` now, or null. Everything is asked again
 * here, before a test and before the merge, rather than taken from the label:
 * anyone who can triage can add that.
 */
async function reasonToWait(queue, entry) {
  const { github, core, owner, repo, autoMergeEnabledRaw } = queue;
  const { data: pr } = await github.rest.pulls.get({ owner, repo, pull_number: entry.number });
  if (pr.state !== "open" || pr.draft || pr.base.ref !== queue.branch) return "it is not open for merging";
  if (pr.head.sha !== entry.headSha) return "it has a newer commit";
  if (!(await gatePassed(queue, entry.headSha))) return `${sync.GATE_CHECK_NAME} has not passed`;
  const decision = await sync.resolveReviewDecision(github, owner, repo, entry.number);
  if (!(await sync.approvalCoversMergeHead(github, owner, repo, entry.number, pr, decision))) {
    return "nobody approved this exact commit";
  }
  if (await queuedByPerson(queue, entry)) return null;
  if (!sync.parseAutoMergeEnabled(autoMergeEnabledRaw, core)) return "auto-merge is switched off";
  const files = await github.paginate(github.rest.pulls.listFiles, {
    owner,
    repo,
    pull_number: entry.number,
    per_page: 100,
  });
  const blocked = sync.autoMergeBlockedReason(files);
  return blocked && `${blocked}, so a person with write access has to queue this commit`;
}

async function headOfMain({ github, owner, repo, branch }) {
  const { data } = await github.rest.git.getRef({ owner, repo, ref: `heads/${branch}` });
  return data.object.sha;
}

/** Whether a test on top of `baseSha` still says how `main` would turn out. */
async function baseIsCurrent({ github, owner, repo }, baseSha, mainSha) {
  if (baseSha === mainSha) return true;
  const { data } = await github.rest.repos.compareCommitsWithBasehead({
    owner,
    repo,
    basehead: `${baseSha}...${mainSha}`,
  });
  const files = data.files ?? [];
  return (
    data.status === "ahead" &&
    files.length < MAX_COMPARED_FILES &&
    files
      .flatMap((file) => [file.filename, file.previous_filename].filter(Boolean))
      .every((path) => GENERATED_PATHS.some((prefix) => path.startsWith(prefix)))
  );
}

/** The newest run of each test workflow on the test's commit. */
async function testRuns({ github, owner, repo }, test) {
  const newest = [];
  for (const workflow of TEST_WORKFLOWS) {
    const { data } = await github.rest.actions.listWorkflowRuns({
      owner,
      repo,
      workflow_id: workflow,
      event: DISPATCH_EVENT,
      branch: test.branch,
    });
    // The same pull request can be tested twice on the same base.
    const [run] = data.workflow_runs
      .filter((candidate) => candidate.head_sha === test.sha)
      .sort((a, b) => b.id - a.id);
    newest.push({ workflow, run: run ?? null });
  }
  return newest;
}

/** Whether rerun-unacquired-jobs.yml is about to run the failed jobs again. */
async function willBeRerun({ github, owner, repo }, { workflow, run }) {
  if (workflow !== CI_WORKFLOW || run.conclusion !== "failure") return false;
  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    owner,
    repo,
    run_id: run.id,
    filter: "latest",
    per_page: 100,
  });
  return shouldRerun(jobs, run.run_attempt);
}

/** How the test stands, as `{ verdict, reason }`. */
async function judge(queue, test) {
  const { github, owner, repo, now } = queue;
  const { data } = await github.rest.repos.getCommit({ owner, repo, ref: test.sha });
  const age = now() - Date.parse(data.commit.committer.date);
  const runs = await testRuns(queue, test);
  for (const entry of runs) {
    if (entry.run?.status !== "completed" || entry.run.conclusion === "success") continue;
    if (await willBeRerun(queue, entry)) continue;
    return {
      verdict: VERDICT.FAILED,
      reason: `[${entry.run.name}](${entry.run.html_url}) ended with \`${entry.run.conclusion}\` on \`${queue.branch}\` plus this pull request.`,
    };
  }
  if (runs.every(({ run }) => run?.conclusion === "success")) return { verdict: VERDICT.PASSED };
  if (runs.some(({ run }) => !run) && age > START_GRACE_MS) return { verdict: VERDICT.LOST };
  if (age > TEST_TIMEOUT_MS) {
    return {
      verdict: VERDICT.FAILED,
      reason: `The test did not finish within ${TEST_TIMEOUT_MS / 3_600_000} hours.`,
    };
  }
  return { verdict: VERDICT.WAITING };
}

async function deleteBranch({ writer, owner, repo }, branch) {
  try {
    await writer.rest.git.deleteRef({ owner, repo, ref: `heads/${branch}` });
  } catch (err) {
    if (!GONE.has(err.status)) throw err;
  }
}

/** Ends a test: stops what still runs and deletes its branch. */
async function discard(queue, test) {
  const { github, owner, repo } = queue;
  for (const { run } of await testRuns(queue, test)) {
    if (!run || run.status === "completed") continue;
    try {
      await github.rest.actions.cancelWorkflowRun({ owner, repo, run_id: run.id });
    } catch (err) {
      if (err.status !== HTTP_CONFLICT) throw err; // It just finished.
    }
  }
  await deleteBranch(queue, test.branch);
}

/** Takes a pull request out of the queue and says why on it. */
async function giveUp({ github, core, owner, repo }, { number, headSha }, reason) {
  core.info(`PR #${number}: removed from the merge queue: ${reason}`);
  // First, as it keeps sync-pr-labels.js from queueing the same commit again.
  await github.rest.checks.create({
    owner,
    repo,
    name: QUEUE_CHECK_NAME,
    head_sha: headSha,
    status: "completed",
    conclusion: "failure",
    output: { title: "Removed from the merge queue", summary: reason },
  });
  try {
    await github.rest.issues.removeLabel({ owner, repo, issue_number: number, name: MERGE_QUEUE_LABEL.name });
  } catch (err) {
    if (!GONE.has(err.status)) throw err;
  }
  await github.rest.issues.createComment({
    owner,
    repo,
    issue_number: number,
    body:
      `**Removed from the merge queue.** ${reason}\n\n` +
      `Push a fix, or add the \`${MERGE_QUEUE_LABEL.name}\` label again to retry this commit.`,
  });
}

async function mergeTested(queue, entry) {
  const { github, writer, core, owner, repo } = queue;
  try {
    // `sha`: only the commit that was tested may be merged.
    await writer.rest.pulls.merge({
      owner,
      repo,
      pull_number: entry.number,
      merge_method: "squash",
      sha: entry.headSha,
    });
  } catch (err) {
    if (!MERGE_REFUSED.has(err.status)) throw err;
    await giveUp(queue, entry, `The test passed, but GitHub refused the merge: ${err.message}`);
    return;
  }
  core.info(`PR #${entry.number}: merged by the merge queue.`);
  const { data: pr } = await github.rest.pulls.get({ owner, repo, pull_number: entry.number });
  if (sync.isSameRepoPr(pr)) await deleteBranch(queue, pr.head.ref);
}

/**
 * Takes a started test as far as it goes. Returns true while it still runs.
 * `finished` collects the pull requests this run is done with, because
 * GitHub's lists can still show them as queued for a moment.
 */
async function advance(queue, test, entries, finished) {
  const { core } = queue;
  const entry = entries.find(({ number, headSha }) => number === test.number && headSha === test.headSha);
  const obstacle = entry ? await reasonToWait(queue, entry) : "it left the queue or has a newer commit";
  if (obstacle) {
    core.info(`PR #${test.number}: test stopped: ${obstacle}.`);
    await discard(queue, test);
    return false;
  }
  const mainSha = await headOfMain(queue);
  if (!(await baseIsCurrent(queue, test.baseSha, mainSha))) {
    core.info(`PR #${test.number}: ${queue.branch} moved to ${mainSha}, testing again.`);
    await discard(queue, test);
    return false;
  }
  const { verdict, reason } = await judge(queue, test);
  core.info(`PR #${test.number}: test ${verdict}.`);
  if (verdict === VERDICT.WAITING) return true;
  if (verdict === VERDICT.PASSED) await mergeTested(queue, entry);
  if (verdict === VERDICT.FAILED) await giveUp(queue, entry, reason);
  if (verdict !== VERDICT.LOST) finished.add(entry.number);
  await discard(queue, test);
  return false;
}

/** Starts testing `entry`. Returns false when it cannot be merged at all. */
async function startTest(queue, entry) {
  const { writer, core, owner, repo } = queue;
  const baseSha = await headOfMain(queue);
  const branch = testBranchName({ ...entry, baseSha });
  await writer.rest.git.createRef({ owner, repo, ref: `refs/heads/${branch}`, sha: baseSha });
  try {
    const { status } = await writer.rest.repos.merge({
      owner,
      repo,
      base: branch,
      head: entry.headSha,
      commit_message: `Test #${entry.number} on top of ${queue.branch}`,
    });
    if (status === HTTP_NO_CONTENT) {
      await deleteBranch(queue, branch);
      await giveUp(queue, entry, `\`${queue.branch}\` already contains this commit.`);
      return false;
    }
    for (const workflow of TEST_WORKFLOWS) {
      await writer.rest.actions.createWorkflowDispatch({ owner, repo, workflow_id: workflow, ref: branch });
    }
  } catch (err) {
    await deleteBranch(queue, branch);
    if (err.status !== HTTP_CONFLICT) throw err;
    await giveUp(queue, entry, `It conflicts with \`${queue.branch}\`.`);
    return false;
  }
  core.info(`PR #${entry.number}: testing on top of ${baseSha} as ${branch}.`);
  return true;
}

async function main({ github, writer, context, core, autoMergeEnabledRaw, now = Date.now }) {
  const { owner, repo } = context.repo;
  const branch = context.payload.repository.default_branch;
  const queue = { github, writer, core, owner, repo, branch, autoMergeEnabledRaw, now };

  await ensureLabelExists(github, owner, repo, MERGE_QUEUE_LABEL);
  const entries = await queuedEntries(queue);
  const finished = new Set();
  for (const test of await runningTests(queue)) {
    if (await advance(queue, test, entries, finished)) return;
  }
  for (const entry of entries) {
    if (finished.has(entry.number)) continue;
    const obstacle = await reasonToWait(queue, entry);
    if (obstacle) {
      core.info(`PR #${entry.number}: waiting: ${obstacle}.`);
      continue;
    }
    if (await startTest(queue, entry)) return;
  }
  core.info("Nothing to test.");
}

module.exports = {
  GENERATED_PATHS,
  MAX_COMPARED_FILES,
  START_GRACE_MS,
  TEST_TIMEOUT_MS,
  TEST_WORKFLOWS,
  main,
  testBranchName,
};
