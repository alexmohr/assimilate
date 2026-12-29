// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Pins which `main` run a PR's coverage is compared against: `main` at the
// exact commit the PR's CI merged onto whenever that measurement exists, and
// the newest `main` run with coverage only as a labelled fallback.

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { after, test } = require("node:test");

const {
  BaselineKind,
  MAX_SKIP_CI_HOPS,
  awaitedBaseRun,
  readBaseSha,
  selectBaselineRun,
} = require("../lib/coverage-baseline.js");

const BASE_SHA = "a".repeat(40);
const NEWER_SHA = "b".repeat(40);
const PARENT_SHA = "c".repeat(40);

function run(id, headSha, { status = "completed", conclusion = "success", createdAt = "2026-09-30T10:00:00Z" } = {}) {
  return { id, head_sha: headSha, status, conclusion, created_at: createdAt };
}

// A fake of the endpoints the selection reads. `runs` is every `main` push
// run, filtered by the `event` and `branch` parameters the way the API does;
// `artifactsByRun` maps a run id to its artifacts; `commits` maps a sha to
// its message and parents (any other sha is an ordinary commit).
function fakeGithub(runs, artifactsByRun = {}, commits = {}) {
  const calls = [];
  return {
    calls,
    rest: {
      actions: {
        listWorkflowRuns: async (params) => {
          calls.push(params);
          const event = (r) => r.event ?? "push";
          const branch = (r) => r.head_branch ?? "main";
          const matching = runs.filter(
            (r) =>
              (params.head_sha === undefined || r.head_sha === params.head_sha) &&
              (params.status === undefined || r.conclusion === params.status) &&
              (params.event === undefined || event(r) === params.event) &&
              (params.branch === undefined || branch(r) === params.branch),
          );
          return { data: { workflow_runs: matching } };
        },
        listWorkflowRunArtifacts: async ({ run_id: runId, name }) => ({
          data: { artifacts: (artifactsByRun[runId] || []).filter((a) => a.name === name) },
        }),
      },
      repos: {
        getCommit: async ({ ref }) => {
          const commit = commits[ref] || { message: "feat: an ordinary change", parents: [] };
          return {
            data: {
              commit: { message: commit.message },
              parents: commit.parents.map((sha) => ({ sha })),
            },
          };
        },
      },
    },
  };
}

function recapture(parent) {
  return { message: "docs(screenshots): recapture after abc1234 [skip ci]", parents: [parent] };
}

const coverage = [{ name: "coverage-final", expired: false }];

function select(github, baseSha) {
  return selectBaselineRun({ github, owner: "o", repo: "r", defaultBranch: "main", baseSha });
}

test("the_run_for_the_merge_base_is_preferred_over_a_newer_main_run", async () => {
  const github = fakeGithub(
    [run(1, BASE_SHA, { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
    { 1: coverage, 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 1, "main moving on after the PR's CI must not move the baseline");
  assert.equal(selected.kind, BaselineKind.EXACT);
  assert.match(selected.note, /aaaaaaa/);
});

test("a_merge_base_run_with_an_unrelated_failure_still_counts", async () => {
  // A clippy failure fails the run, but the coverage jobs still produced the
  // artifact - and it is still the only measurement of that exact commit.
  const github = fakeGithub(
    [run(1, BASE_SHA, { conclusion: "failure" }), run(2, NEWER_SHA)],
    { 1: coverage, 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 1);
  assert.equal(selected.kind, BaselineKind.EXACT);
});

test("an_unfinished_merge_base_run_falls_back_to_latest_main", async () => {
  const github = fakeGithub(
    [run(1, BASE_SHA, { status: "in_progress", conclusion: null }), run(2, NEWER_SHA)],
    { 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 2);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
  assert.match(selected.note, /no finished CI run with coverage for aaaaaaa/);
});

test("a_merge_base_run_with_coverage_counts_while_other_jobs_wait", async () => {
  // macOS jobs can queue for hours after the coverage jobs are done.
  const github = fakeGithub(
    [run(1, BASE_SHA, { status: "queued", conclusion: null }), run(2, NEWER_SHA)],
    { 1: coverage, 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 1);
  assert.equal(selected.kind, BaselineKind.EXACT);
});

test("a_merge_base_run_without_coverage_falls_back_to_latest_main", async () => {
  const github = fakeGithub(
    [run(1, BASE_SHA, { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
    { 1: [{ name: "coverage-final", expired: true }], 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 2);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
});

test("an_artifact_without_a_recorded_base_falls_back_to_latest_main", async () => {
  const github = fakeGithub(
    [run(1, BASE_SHA, { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
    { 1: coverage, 2: coverage },
  );

  const selected = await select(github, null);

  assert.equal(selected.run.id, 2, "the fallback is the newest successful main run, as before");
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
  assert.match(selected.note, /does not record which commit/);
  assert.ok(
    github.calls.every((params) => params.head_sha === undefined),
    "no base commit means no lookup by one",
  );
});

test("no_successful_main_run_at_all_selects_nothing", async () => {
  const selected = await select(fakeGithub([]), null);

  assert.equal(selected.run, null);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
});

// The screenshot job follows each merge with a `[skip ci]` recapture commit,
// so `main`'s tip - the base of most PRs - is one CI never ran on. Its
// coverage is its parent's.
test("a_skip_ci_base_is_measured_by_the_nearest_commit_ci_ran_on", async () => {
  const github = fakeGithub(
    [
      run(1, PARENT_SHA, { createdAt: "2026-09-30T08:00:00Z" }),
      run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" }),
    ],
    { 1: coverage, 2: coverage },
    { [BASE_SHA]: recapture(PARENT_SHA) },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 1, "the recapture's parent, not whichever main run is newest");
  assert.equal(selected.kind, BaselineKind.SKIP_CI_ANCESTOR);
  assert.match(selected.note, /merged onto aaaaaaa, which CI skipped/);
  assert.match(selected.note, /at ccccccc/);
  assert.match(selected.note, /1 `\[skip ci\]` commit down/);
});

test("every_skip_marker_github_honours_is_walked_past", async () => {
  for (const marker of ["[skip ci]", "[ci skip]", "[no ci]", "[skip actions]", "[actions skip]", "[Skip CI]"]) {
    const github = fakeGithub(
      [run(1, PARENT_SHA, { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
      { 1: coverage, 2: coverage },
      { [BASE_SHA]: { message: `docs: recapture ${marker}`, parents: [PARENT_SHA] } },
    );

    const selected = await select(github, BASE_SHA);

    assert.equal(selected.run.id, 1, `${marker} is a commit CI skipped`);
    assert.equal(selected.kind, BaselineKind.SKIP_CI_ANCESTOR);
  }
});

test("a_base_ci_did_not_skip_is_not_walked_past", async () => {
  // An ordinary commit with no run yet may change code, so its parent's
  // coverage is not its own: this stays the labelled fallback.
  const github = fakeGithub(
    [run(1, PARENT_SHA, { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
    { 1: coverage, 2: coverage },
    { [BASE_SHA]: { message: "feat: a change", parents: [PARENT_SHA] } },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 2);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
});

test("the_skip_ci_walk_stops_after_its_hop_limit", async () => {
  // A chain of recaptures longer than the limit, with a measured commit at
  // its end: the walk gives up before reaching it.
  const shas = Array.from({ length: MAX_SKIP_CI_HOPS + 2 }, (_, i) => i.toString(16).padStart(40, "0"));
  const commits = Object.fromEntries(shas.slice(0, -1).map((sha, i) => [sha, recapture(shas[i + 1])]));
  const github = fakeGithub(
    [run(1, shas[shas.length - 1], { createdAt: "2026-09-30T08:00:00Z" }), run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z" })],
    { 1: coverage, 2: coverage },
    commits,
  );

  const selected = await select(github, shas[0]);

  assert.equal(selected.run.id, 2);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
});

test("the_fallback_picks_the_newest_green_run_without_the_status_filter", async () => {
  // GitHub's `status=success` filter left `main`'s newest green run out of
  // its answer, so the fallback fell a day behind. The selection asks without
  // it and filters on the conclusion itself.
  const github = fakeGithub([
    run(1, PARENT_SHA, { createdAt: "2026-09-30T08:00:00Z" }),
    run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z", conclusion: "failure" }),
    run(3, BASE_SHA, { createdAt: "2026-09-30T10:00:00Z", status: "in_progress", conclusion: null }),
  ]);

  const selected = await select(github, null);

  assert.equal(selected.run.id, 1, "the newest run that finished green, skipping a failed and a running one");
  assert.ok(
    github.calls.every((params) => params.status === undefined),
    "the API's status filter is not trusted",
  );
});

test("the_fallback_takes_coverage_from_a_run_another_job_failed", async () => {
  // `main` went days without a green run because one job could not sign.
  const github = fakeGithub(
    [
      run(1, PARENT_SHA, { createdAt: "2026-09-29T08:00:00Z" }),
      run(2, NEWER_SHA, { createdAt: "2026-09-30T09:00:00Z", conclusion: "failure" }),
      run(3, BASE_SHA, { createdAt: "2026-09-30T10:00:00Z", conclusion: "cancelled" }),
    ],
    { 1: coverage, 2: coverage },
  );

  const selected = await select(github, BASE_SHA);

  assert.equal(selected.run.id, 2);
  assert.equal(selected.kind, BaselineKind.LATEST_MAIN);
});

function awaited(github, baseSha) {
  return awaitedBaseRun({ github, owner: "o", repo: "r", defaultBranch: "main", baseSha });
}

const unfinished = { status: "queued", conclusion: null };

test("an_unfinished_base_run_is_waited_for_until_it_has_coverage", async () => {
  const runs = [run(1, BASE_SHA, unfinished), run(2, NEWER_SHA)];

  assert.equal((await awaited(fakeGithub(runs, { 2: coverage }), BASE_SHA)).id, 1);
  assert.equal(await awaited(fakeGithub(runs, { 1: coverage, 2: coverage }), BASE_SHA), null);
});

test("a_base_run_that_ended_without_coverage_is_not_waited_for", async () => {
  assert.equal(await awaited(fakeGithub([run(1, BASE_SHA, { conclusion: "failure" })]), BASE_SHA), null);
  assert.equal(await awaited(fakeGithub([]), BASE_SHA), null);
  assert.equal(await awaited(fakeGithub([run(1, BASE_SHA, unfinished)]), null), null);
});

test("the_run_below_a_skip_ci_base_is_waited_for", async () => {
  const github = fakeGithub([run(1, PARENT_SHA, unfinished)], {}, { [BASE_SHA]: recapture(PARENT_SHA) });

  assert.equal((await awaited(github, BASE_SHA)).id, 1);
});

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "coverage-baseline-"));
after(() => fs.rmSync(tmpRoot, { recursive: true, force: true }));

test("read_base_sha_accepts_only_a_full_commit_id", () => {
  const write = (name, content) => {
    const filePath = path.join(tmpRoot, name);
    fs.writeFileSync(filePath, content);
    return filePath;
  };

  assert.equal(readBaseSha(write("ok.sha", `${BASE_SHA.toUpperCase()}\n`)), BASE_SHA);
  assert.equal(readBaseSha(write("empty.sha", "")), null, "a failed `git cat-file` leaves an empty file");
  assert.equal(readBaseSha(write("short.sha", "abc1234")), null);
  assert.equal(readBaseSha(write("junk.sha", "main; rm -rf /")), null);
  assert.equal(readBaseSha(path.join(tmpRoot, "absent.sha")), null);
});
