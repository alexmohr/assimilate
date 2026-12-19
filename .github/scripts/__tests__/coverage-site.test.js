// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Pins which CI run's coverage report pages.yml publishes under /coverage/:
// the newest push run of ci.yml on the default branch, never a pull
// request's artifact of the same name.

const assert = require("node:assert/strict");
const { test } = require("node:test");

const { ARTIFACT_NAME, latestCoverageSiteRun } = require("../lib/coverage-site.js");

const REPO_ID = 1;

function artifact(runId, createdAt, { branch = "main", headRepo = REPO_ID, expired = false } = {}) {
  return {
    expired,
    created_at: createdAt,
    workflow_run: { id: runId, head_branch: branch, repository_id: REPO_ID, head_repository_id: headRepo },
  };
}

function run(id, { event = "push", branch = "main", path = ".github/workflows/ci.yml" } = {}) {
  return { id, event, head_branch: branch, path };
}

function fakeGithub(artifacts, runs) {
  const calls = { artifactQueries: [], runLookups: [] };
  const github = {
    rest: {
      actions: {
        listArtifactsForRepo: async (params) => {
          calls.artifactQueries.push(params);
          return { data: { artifacts } };
        },
        getWorkflowRun: async ({ run_id }) => {
          calls.runLookups.push(run_id);
          return { data: runs.find((r) => r.id === run_id) };
        },
      },
    },
  };
  return { github, calls };
}

test("the newest push run on the default branch wins", async () => {
  const { github, calls } = fakeGithub(
    [artifact(10, "2026-12-01T00:00:00Z"), artifact(12, "2026-12-03T00:00:00Z"), artifact(11, "2026-12-02T00:00:00Z")],
    [run(10), run(11), run(12)],
  );
  assert.equal(await latestCoverageSiteRun(github, "o", "r", "main"), 12);
  assert.deepEqual(calls.artifactQueries, [{ owner: "o", repo: "r", name: ARTIFACT_NAME, per_page: 100 }]);
  assert.deepEqual(calls.runLookups, [12]);
});

test("expired artifacts, other branches and forks are skipped without a lookup", async () => {
  const { github, calls } = fakeGithub(
    [
      artifact(13, "2026-12-04T00:00:00Z", { expired: true }),
      artifact(14, "2026-12-05T00:00:00Z", { branch: "feature" }),
      artifact(15, "2026-12-06T00:00:00Z", { headRepo: 99 }),
      artifact(10, "2026-12-01T00:00:00Z"),
    ],
    [run(10)],
  );
  assert.equal(await latestCoverageSiteRun(github, "o", "r", "main"), 10);
  assert.deepEqual(calls.runLookups, [10]);
});

test("a run that is not ci.yml's push run never publishes", async () => {
  const { github } = fakeGithub(
    [
      artifact(20, "2026-12-03T00:00:00Z"),
      artifact(21, "2026-12-02T00:00:00Z"),
      artifact(22, "2026-12-01T00:00:00Z"),
      artifact(23, "2026-11-30T00:00:00Z"),
    ],
    [
      run(20, { event: "pull_request" }),
      run(21, { path: ".github/workflows/other.yml" }),
      run(22, { branch: "feature" }),
      run(23),
    ],
  );
  assert.equal(await latestCoverageSiteRun(github, "o", "r", "main"), 23);
});

test("without any report there is nothing to publish", async () => {
  const { github } = fakeGithub([artifact(30, "2026-12-01T00:00:00Z", { expired: true })], []);
  assert.equal(await latestCoverageSiteRun(github, "o", "r", "main"), null);
});
