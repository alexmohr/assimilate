// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Pins the coverage regression gate: a PR that raises the aggregate percentage
// passes it, and for any other there is ZERO TOLERANCE - any line present on
// both sides that loses coverage, and any rise in uncovered lines, is a
// regression, however small its effect on the percentage. (A lower percentage
// alone isn't one: deleting covered code lowers it without any test losing
// reach - see `deleting_a_covered_line_passes`.)
//
// This exists because the tempting "fix" for a noisy gate is an epsilon - let
// coverage drop by a hundredth, or compare at the two decimals the message
// prints - and that turns "aggregate coverage must not drop" into a
// suggestion. Coverage noise is a determinism bug in the tests (see #489,
// which removed the last known source of it by tracking fire-and-forget
// spawns); it is not a reason to widen the gate. If a future change adds a
// tolerance, `sub_precision_decrease_is_still_a_regression` below fails, so
// widening the gate requires visibly editing a test rather than quietly
// editing one comparison.

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { after, test } = require("node:test");

const { analyzeDiff } = require("../analyze-coverage-diff.js");

// An lcov report with `total` instrumented lines in one file, the first
// `covered` of them hit. Enough for the aggregate percentage, which is all
// these cases turn on.
function lcov(covered, total) {
  const lines = ["SF:src/example.rs"];
  for (let i = 1; i <= total; i += 1) lines.push(`DA:${i},${i <= covered ? 1 : 0}`);
  lines.push("end_of_record", "");
  return lines.join("\n");
}

// One directory for the whole suite, removed when it finishes, so repeated
// local runs don't leave a trail of coverage-gate-* directories behind.
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "coverage-gate-"));
after(() => fs.rmSync(tmpRoot, { recursive: true, force: true }));

let caseCount = 0;

function writeLcovPair(baseCounts, prCounts) {
  caseCount += 1;
  const dir = path.join(tmpRoot, `case-${caseCount}`);
  fs.mkdirSync(dir);
  const basePath = path.join(dir, "base.info");
  const prPath = path.join(dir, "pr.info");
  fs.writeFileSync(basePath, lcov(...baseCounts));
  fs.writeFileSync(prPath, lcov(...prCounts));
  return { basePath, prPath };
}

// `analyzeDiff` also walks the PR's changed files to flag uncovered new
// lines; these cases are about the aggregate check, so the PR touches
// nothing.
const noChangedFiles = { paginate: async () => [], rest: { pulls: { listFiles: {} } } };

async function analyze(baseCounts, prCounts, github = noChangedFiles) {
  const { basePath, prPath } = writeLcovPair(baseCounts, prCounts);
  return analyzeDiff({
    github,
    owner: "o",
    repo: "r",
    prNumber: 1,
    prLcovPath: prPath,
    baseLcovPath: basePath,
  });
}

test("sub_precision_decrease_is_still_a_regression", async () => {
  // 32416/40000 = 81.04%, 32415/40000 = 81.0375%. Both print as "81.04%", so
  // any comparison done at the reported precision - or with an epsilon of a
  // hundredth of a point - would call this equal and let it through.
  const result = await analyze([32416, 40000], [32415, 40000]);

  assert.equal(result.ok, false, "a one-line drop must fail the gate, however small");
  assert.match(result.findings.join("\n"), /Aggregate line coverage decreased/);
});

test("visible_decrease_is_a_regression", async () => {
  const result = await analyze([32416, 40000], [32000, 40000]);

  assert.equal(result.ok, false);
  assert.match(result.findings.join("\n"), /Aggregate line coverage decreased/);
});

test("unchanged_coverage_passes", async () => {
  const result = await analyze([32416, 40000], [32416, 40000]);

  assert.equal(result.ok, true, "equal coverage is not a decrease");
  assert.deepEqual(result.findings, []);
});

test("increased_coverage_passes", async () => {
  const result = await analyze([32416, 40000], [32417, 40000]);

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("missing_artifact_passes_rather_than_blocking", async () => {
  const { basePath } = writeLcovPair([32416, 40000], [32416, 40000]);
  const result = await analyzeDiff({
    github: noChangedFiles,
    owner: "o",
    repo: "r",
    prNumber: 1,
    prLcovPath: path.join(path.dirname(basePath), "absent.info"),
    baseLcovPath: basePath,
  });

  assert.equal(result.ok, true, "a PR predating the coverage artifact is not a failure");
});

test("new_line_without_coverage_is_reported", async () => {
  const github = {
    paginate: async () => [
      {
        filename: "src/example.rs",
        patch: "@@ -1,0 +1,1 @@\n+let uncovered = true;",
      },
    ],
    rest: { pulls: { listFiles: {} } },
  };
  // Line 1 is covered in the base pair above, so make it uncovered here by
  // covering nothing at all.
  const result = await analyze([0, 10], [0, 10], github);

  assert.equal(result.ok, false);
  assert.match(result.findings.join("\n"), /src\/example\.rs:1 is new\/changed but has no test coverage/);
});

// The Rust reports (cargo-llvm-cov, and the e2e backend report ci.yml
// rewrites to the workspace) carry absolute paths under the CI checkout,
// while GitHub names a PR's files relative to the repository root.
const WORKSPACE = "/home/runner/work/assimilate/assimilate";

function lcovAt(sourcePath, hitsByLine) {
  const lines = [`SF:${sourcePath}`];
  for (const [lineNo, hits] of hitsByLine) lines.push(`DA:${lineNo},${hits}`);
  lines.push("end_of_record");
  return lines.join("\n");
}

async function analyzeReports(baseReport, prReport, github = noChangedFiles, commits = {}) {
  caseCount += 1;
  const dir = path.join(tmpRoot, `case-${caseCount}`);
  fs.mkdirSync(dir);
  const baseLcovPath = path.join(dir, "base.info");
  const prLcovPath = path.join(dir, "pr.info");
  fs.writeFileSync(baseLcovPath, `${baseReport}\n`);
  fs.writeFileSync(prLcovPath, `${prReport}\n`);
  return analyzeDiff({
    github,
    owner: "o",
    repo: "r",
    prNumber: 1,
    prLcovPath,
    baseLcovPath,
    workspaceRoot: WORKSPACE,
    ...commits,
  });
}

function changedFiles(...files) {
  return { paginate: async () => files, rest: { pulls: { listFiles: {} } } };
}

test("new_rust_line_without_coverage_is_reported_despite_absolute_lcov_paths", async () => {
  const report = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
    [1, 1],
    [2, 0],
  ]);
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,1 +1,2 @@\n fn covered() {}\n+fn uncovered() {}",
  });

  const result = await analyzeReports(report, report, github);

  assert.equal(result.ok, false, "a Rust line no test reaches must be flagged like any other");
  assert.match(result.findings.join("\n"), /crates\/server\/src\/lib\.rs:2 is new\/changed but has no test coverage/);
});

test("sub_precision_decrease_is_still_a_regression_with_absolute_paths", async () => {
  const hits = (covered) => Array.from({ length: 40000 }, (_, i) => [i + 1, i < covered ? 1 : 0]);
  const result = await analyzeReports(
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, hits(32416)),
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, hits(32415)),
  );

  assert.equal(result.ok, false, "normalizing paths must not open a tolerance");
  assert.match(result.findings.join("\n"), /Aggregate line coverage decreased/);
});

test("unit_and_e2e_records_of_one_file_are_one_file", async () => {
  // The same Rust file reported once by the unit run and once by the e2e run:
  // line 2 is reached only by e2e, and still counts as covered.
  const report = [
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, 0],
    ]),
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 0],
      [2, 3],
    ]),
  ].join("\n");
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,1 +1,2 @@\n fn covered() {}\n+fn covered_by_e2e() {}",
  });

  const result = await analyzeReports(report, report, github);

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("toolchain_sources_outside_the_workspace_do_not_count", async () => {
  // The toolchain's own thread-local shims pick up whichever dependency
  // statics a run happened to initialise. No change in this repository can
  // cover or uncover them.
  const own = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [[1, 1]]);
  const std = (hits) => lcovAt("/rustc/0123abcd/library/std/src/sys/thread_local/native/mod.rs", [[105, hits]]);

  const result = await analyzeReports(`${own}\n${std(1)}`, `${own}\n${std(0)}`);

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("a_workspace_root_that_matches_nothing_fails_instead_of_ungating_rust", async () => {
  const report = lcovAt("/somewhere/else/crates/server/src/lib.rs", [
    [1, 1],
    [2, 1],
  ]);

  const result = await analyzeReports(report, report);

  assert.equal(result.ok, false, "dropping every Rust line must not read as a pass");
  assert.match(result.findings.join("\n"), /lies outside the workspace/);
});

test("an_aggregate_drop_names_the_lines_that_lost_coverage_outside_the_diff", async () => {
  const untouched = (hits) => lcovAt(`${WORKSPACE}/crates/server/src/tunnel.rs`, [[7, hits]]);
  const touched = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [[1, 1]]);
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,1 +1,1 @@\n-fn old() {}\n+fn covered() {}",
  });

  const result = await analyzeReports(`${touched}\n${untouched(2)}`, `${touched}\n${untouched(0)}`, github);

  assert.equal(result.ok, false, "a lost line fails the gate whether or not the PR touched it");
  assert.match(
    result.findings.join("\n"),
    /1 line\(s\) in files this PR does not change lost coverage: `crates\/server\/src\/tunnel\.rs:7`/,
  );
});

test("deleting_a_covered_line_passes", async () => {
  // With coverage below 100%, removing a covered line lowers the aggregate
  // percentage (2/3 to 1/2 here) although no test lost any reach - the shape
  // of a PR deleting tested dead code. Line 3 moves up to line 2, so lining
  // the reports up by raw line number would read that as line 2 losing
  // coverage; the patch says it's the same uncovered line as before.
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,3 +1,2 @@\n fn stays() {}\n-fn removed_and_covered() {}\n fn uncovered() {}",
  });

  const result = await analyzeReports(
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, 1],
      [3, 0],
    ]),
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, 0],
    ]),
    github,
  );

  assert.equal(result.ok, true, "deleting covered code is not a coverage regression");
  assert.deepEqual(result.findings, []);
});

test("a_line_kept_in_a_changed_file_that_loses_coverage_fails", async () => {
  // The PR deletes line 1; old line 3 is now line 2 and no test reaches it.
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,3 +1,2 @@\n-fn removed() {}\n fn stays_covered() {}\n fn loses_its_test() {}",
  });

  const result = await analyzeReports(
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, 1],
      [3, 1],
    ]),
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, 0],
    ]),
    github,
  );

  assert.equal(result.ok, false, "a surviving line that no test reaches any more is a regression");
  const message = result.findings.join("\n");
  assert.match(message, /Aggregate line coverage decreased/);
  assert.match(message, /No line in a file this PR leaves alone lost coverage/);
  assert.match(message, /1 line\(s\) this PR keeps in files it changes lost coverage: `crates\/server\/src\/lib\.rs:2`/);
});

test("a_lost_line_passes_when_the_aggregate_rises", async () => {
  // Four newly covered lines lift the percentage from 66.67% to 71.43%:
  // coverage going up is not a failure.
  const untouched = (hits) => lcovAt(`${WORKSPACE}/crates/server/src/tunnel.rs`, [[7, hits]]);
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,1 +1,5 @@\n fn covered() {}\n+fn a() {}\n+fn b() {}\n+fn c() {}\n+fn d() {}",
  });
  const lib = (lines) => lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, lines);

  const result = await analyzeReports(
    `${lib([
      [1, 1],
      [9, 0],
    ])}\n${untouched(1)}`,
    `${lib([
      [1, 1],
      [2, 1],
      [3, 1],
      [4, 1],
      [5, 1],
      [13, 0],
    ])}\n${untouched(0)}`,
    github,
  );

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("a_lost_line_fails_when_the_aggregate_stays_equal", async () => {
  const report = (first, second) =>
    lcovAt(`${WORKSPACE}/crates/server/src/tunnel.rs`, [
      [1, first],
      [2, second],
    ]);

  const result = await analyzeReports(report(1, 0), report(0, 1));

  assert.equal(result.ok, false, "only a rise excuses a lost line");
  const message = result.findings.join("\n");
  assert.match(message, /regressed although aggregate coverage stayed at 50\.00%/);
  assert.match(message, /`crates\/server\/src\/tunnel\.rs:1`/);
});

test("an_uncovered_new_line_fails_even_when_the_aggregate_rises", async () => {
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,1 +1,5 @@\n fn covered() {}\n+fn a() {}\n+fn b() {}\n+fn c() {}\n+fn untested() {}",
  });
  const lib = (lines) => lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, lines);

  const result = await analyzeReports(
    lib([
      [1, 1],
      [9, 0],
    ]),
    lib([
      [1, 1],
      [2, 1],
      [3, 1],
      [4, 1],
      [5, 0],
      [13, 0],
    ]),
    github,
  );

  assert.equal(result.ok, false, "a higher percentage does not excuse an untested new line");
  assert.deepEqual(result.findings, ["crates/server/src/lib.rs:5 is new/changed but has no test coverage."]);
});

const BASELINE_SHA = "a".repeat(40);
const BASE_SHA = "b".repeat(40);

// Between the baseline and the PR's base, `main` added a line at the top of
// helpers.rs, moving covered line 1 to 2 and uncovered line 2 to 3. One covered
// line of removed.rs went away, so the aggregate does not rise.
function shiftedByMain(prHelperHits) {
  const compared = [];
  const github = {
    paginate: async () => [],
    rest: {
      pulls: { listFiles: {} },
      repos: {
        compareCommitsWithBasehead: async (params) => {
          compared.push(params.basehead);
          return {
            data: {
              files: [
                { filename: "crates/server/src/helpers.rs", patch: "@@ -0,0 +1,1 @@\n+mod added;" },
                { filename: "crates/server/src/removed.rs", patch: "@@ -1,1 +0,0 @@\n-fn gone() {}" },
              ],
            },
          };
        },
      },
    },
  };
  const helpers = (lines) => lcovAt(`${WORKSPACE}/crates/server/src/helpers.rs`, lines);
  const base = `${helpers([
    [1, 1],
    [2, 0],
    [3, 1],
  ])}\n${lcovAt(`${WORKSPACE}/crates/server/src/removed.rs`, [[1, 1]])}`;
  return { compared, github, base, pr: helpers(prHelperHits) };
}

test("lines_main_moved_after_the_baseline_are_not_lost", async () => {
  const { compared, github, base, pr } = shiftedByMain([
    [2, 1],
    [3, 0],
    [4, 1],
  ]);

  const result = await analyzeReports(base, pr, github, { baselineSha: BASELINE_SHA, baseSha: BASE_SHA });

  assert.deepEqual(compared, [`${BASELINE_SHA}...${BASE_SHA}`]);
  assert.equal(result.ok, true, "every line kept its coverage under its new number");
  assert.deepEqual(result.findings, []);
});

test("a_lost_line_is_found_through_main_s_own_changes", async () => {
  const { github, base, pr } = shiftedByMain([
    [2, 0],
    [3, 0],
    [4, 1],
  ]);

  const result = await analyzeReports(base, pr, github, { baselineSha: BASELINE_SHA, baseSha: BASE_SHA });

  assert.equal(result.ok, false);
  assert.match(result.findings.join("\n"), /lost coverage: `crates\/server\/src\/helpers\.rs:2`\./);
});

test("an_exact_baseline_needs_no_comparison_of_main_with_itself", async () => {
  const { compared, github } = shiftedByMain([]);
  const report = lcovAt(`${WORKSPACE}/crates/server/src/helpers.rs`, [[1, 1]]);

  const result = await analyzeReports(report, report, github, { baselineSha: BASE_SHA, baseSha: BASE_SHA });

  assert.equal(result.ok, true);
  assert.deepEqual(compared, []);
});

test("a_lost_line_in_a_renamed_file_is_found_under_its_new_name", async () => {
  const github = changedFiles({
    filename: "crates/server/src/renamed.rs",
    previous_filename: "crates/server/src/original.rs",
    status: "renamed",
    patch: "@@ -1,2 +1,2 @@\n fn kept() {}\n-fn old_name() {}\n+fn new_name() {}",
  });

  const result = await analyzeReports(
    lcovAt(`${WORKSPACE}/crates/server/src/original.rs`, [
      [1, 1],
      [2, 1],
    ]),
    lcovAt(`${WORKSPACE}/crates/server/src/renamed.rs`, [
      [1, 0],
      [2, 1],
    ]),
    github,
  );

  assert.equal(result.ok, false);
  assert.match(result.findings.join("\n"), /`crates\/server\/src\/renamed\.rs:1`/);
});

test("deleting_a_covered_file_passes", async () => {
  const kept = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
    [1, 1],
    [2, 0],
  ]);
  const github = changedFiles({
    filename: "crates/server/src/dead.rs",
    status: "removed",
    patch: "@@ -1,2 +0,0 @@\n-fn dead() {}\n-fn also_dead() {}",
  });

  const result = await analyzeReports(
    `${kept}\n${lcovAt(`${WORKSPACE}/crates/server/src/dead.rs`, [
      [1, 1],
      [2, 1],
    ])}`,
    kept,
    github,
  );

  assert.equal(result.ok, true, "a deleted file's covered lines aren't lost coverage");
  assert.deepEqual(result.findings, []);
});

test("more_uncovered_lines_fail_even_where_no_line_can_be_lined_up", async () => {
  // GitHub omits the patch of a very large diff, so neither the per-line
  // comparison nor the new-line check can see into the file; a rise in
  // uncovered lines still fails the gate.
  const github = changedFiles({ filename: "crates/server/src/huge.rs", status: "modified" });

  const result = await analyzeReports(
    lcovAt(`${WORKSPACE}/crates/server/src/huge.rs`, [[1, 1]]),
    lcovAt(`${WORKSPACE}/crates/server/src/huge.rs`, [
      [1, 1],
      [2, 0],
    ]),
    github,
  );

  assert.equal(result.ok, false);
  const message = result.findings.join("\n");
  assert.match(message, /This PR has 1 more uncovered line\(s\) than main/);
  assert.doesNotMatch(message, /lost coverage/, "no line was lined up, so none can be named as lost");
});

test("uncovered_lines_in_excluded_paths_do_not_count", async () => {
  // Generated bindings no unit test executes aren't a regression, the same
  // way the new-line check doesn't flag them.
  const generated = lcovAt("frontend/src/types/generated/Host.ts", [[1, 0]]);
  const own = lcovAt("frontend/src/main.ts", [[1, 1]]);
  const github = changedFiles({
    filename: "frontend/src/types/generated/Host.ts",
    status: "added",
    patch: "@@ -0,0 +1,1 @@\n+export type Host = { id: number };",
  });

  const result = await analyzeReports(own, `${own}\n${generated}`, github);

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("a_test_helper_losing_coverage_is_not_a_regression", async () => {
  // A helper in a test file stops being called; the source it exercised is
  // still covered, so nothing a user runs lost a test.
  const source = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [[1, 1]]);
  const helper = (hits) => lcovAt(`${WORKSPACE}/crates/server/tests/common/mod.rs`, [[4, hits]]);
  const github = changedFiles({
    filename: "crates/server/tests/common/mod.rs",
    patch: "@@ -1,1 +1,1 @@\n-// old\n+// new",
  });

  const result = await analyzeReports(`${source}\n${helper(1)}`, `${source}\n${helper(0)}`, github);

  assert.equal(result.ok, true);
  assert.deepEqual(result.findings, []);
});

test("lines_after_several_hunks_shift_by_every_hunk_before_them", async () => {
  // Hunk one removes old line 2 (later lines move up one); hunk two adds a
  // line after old line 5 (later lines move back down). Only old line 6 -
  // now line 6 - lost its test.
  const github = changedFiles({
    filename: "crates/server/src/lib.rs",
    patch: "@@ -1,3 +1,2 @@\n a\n-b\n c\n@@ -5,2 +4,3 @@\n e\n+added\n f",
  });
  const lib = (lines) => lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, lines);

  const result = await analyzeReports(
    lib(Array.from({ length: 7 }, (_, i) => [i + 1, 1])),
    lib([
      [1, 1],
      [2, 1],
      [3, 1],
      [4, 1],
      [5, 1],
      [6, 0],
      [7, 1],
    ]),
    github,
  );

  assert.equal(result.ok, false);
  assert.match(
    result.findings.join("\n"),
    /1 line\(s\) this PR keeps in files it changes lost coverage: `crates\/server\/src\/lib\.rs:6`\./,
  );
});

test("renaming_a_test_helper_into_the_source_tree_moves_no_lines_into_the_count", async () => {
  const lines = [
    [1, 0],
    [2, 0],
  ];
  const source = lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [[1, 1]]);
  const github = changedFiles({
    filename: "crates/server/src/promoted.rs",
    previous_filename: "crates/server/tests/helper.rs",
    status: "renamed",
  });

  const result = await analyzeReports(
    `${source}\n${lcovAt(`${WORKSPACE}/crates/server/tests/helper.rs`, lines)}`,
    `${source}\n${lcovAt(`${WORKSPACE}/crates/server/src/promoted.rs`, lines)}`,
    github,
  );

  assert.equal(result.ok, true, "a rename alone changes no coverage");
  assert.deepEqual(result.findings, []);
});

test("renaming_source_into_a_test_directory_does_not_offset_new_uncovered_lines", async () => {
  // The rename takes two uncovered lines out of a per-name count; a file
  // GitHub sent no patch for adds two. Without lining the rename up, the two
  // would cancel out.
  const uncovered = [
    [1, 0],
    [2, 0],
  ];
  const github = changedFiles(
    {
      filename: "crates/server/tests/moved.rs",
      previous_filename: "crates/server/src/moved.rs",
      status: "renamed",
    },
    { filename: "crates/server/src/huge.rs", status: "modified" },
  );

  const result = await analyzeReports(
    `${lcovAt(`${WORKSPACE}/crates/server/src/moved.rs`, uncovered)}\n${lcovAt(`${WORKSPACE}/crates/server/src/huge.rs`, [[1, 1]])}`,
    `${lcovAt(`${WORKSPACE}/crates/server/tests/moved.rs`, uncovered)}\n${lcovAt(`${WORKSPACE}/crates/server/src/huge.rs`, [[1, 1], ...uncovered.map(([n, h]) => [n + 1, h])])}`,
    github,
  );

  assert.equal(result.ok, false);
  assert.match(result.findings.join("\n"), /This PR has 2 more uncovered line\(s\) than main\./);
});

test("the_quoted_percentages_cover_the_same_files_as_the_verdict", async () => {
  // 98 covered generated lines would turn 100% -> 50% of the source into
  // 100% -> 99% of the whole report.
  const generated = lcovAt(
    "frontend/src/types/generated/Host.ts",
    Array.from({ length: 98 }, (_, i) => [i + 1, 1]),
  );
  const source = (hits) =>
    lcovAt(`${WORKSPACE}/crates/server/src/lib.rs`, [
      [1, 1],
      [2, hits],
    ]);

  const result = await analyzeReports(`${source(1)}\n${generated}`, `${source(0)}\n${generated}`);

  assert.equal(result.ok, false);
  const message = result.findings.join("\n");
  assert.match(message, /decreased from 100\.00% \(main\) to 50\.00% \(this PR\)/);
  assert.doesNotMatch(message, /more uncovered line/, "the one lost line is listed, not counted twice");
});
