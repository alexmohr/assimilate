// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Pins the coverage report ci.yml's "Coverage Report" job writes to the job
// summary, and the tracefile and badge the docs site publishes under
// /coverage/.

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { after, test } = require("node:test");

const {
  areaOf,
  badgeColor,
  badgeSvg,
  formatPercent,
  main,
  renderSummary,
  repoTracefile,
  summarize,
} = require("../coverage-report.js");
const { parseLcov } = require("../lib/lcov.js");

const ROOT = "/home/runner/work/assimilate/assimilate";

// A Rust file reported by both the unit and the e2e run (absolute paths, as
// cargo-llvm-cov writes them), a frontend file (repository-relative, as ci.yml
// rewrites them), and a toolchain file outside the workspace.
const LCOV = [
  `SF:${ROOT}/crates/server/src/main.rs`,
  "FN:1,_RNvCs_main",
  "FN:5,9,_RNvCs_helper",
  "FNDA:1,_RNvCs_main",
  "FNDA:0,_RNvCs_helper",
  "DA:1,1",
  "DA:2,1",
  "DA:5,0",
  "DA:6,0",
  "end_of_record",
  `SF:${ROOT}/crates/server/src/main.rs`,
  "FN:5,_RNvCs_helper",
  "FNDA:3,_RNvCs_helper",
  "DA:5,3",
  "DA:6,0",
  "end_of_record",
  "SF:frontend/src/views/Home.vue",
  "FN:3,setup",
  "FNDA:0,setup",
  "DA:3,0",
  "DA:4,0",
  "end_of_record",
  "SF:/rustc/abc/library/std/src/lib.rs",
  "FN:1,std_fn",
  "FNDA:1,std_fn",
  "DA:1,1",
  "end_of_record",
  "",
].join("\n");

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "coverage-report-"));
after(() => fs.rmSync(tmp, { recursive: true, force: true }));

test("parseLcov sums function calls across records of the same file", () => {
  const { functions } = parseLcov(LCOV, { workspaceRoot: ROOT });
  assert.deepEqual(
    [...functions.get("crates/server/src/main.rs")],
    [
      ["_RNvCs_main", 1],
      ["_RNvCs_helper", 3],
    ],
  );
  assert.deepEqual([...functions.get("frontend/src/views/Home.vue")], [["setup", 0]]);
  assert.equal(functions.has("/rustc/abc/library/std/src/lib.rs"), false);
});

test("a function listed without call data counts as not called", () => {
  const { functions } = parseLcov("SF:a.js\nFN:1,a\nDA:1,0\nend_of_record\n");
  assert.deepEqual([...functions.get("a.js")], [["a", 0]]);
});

test("summarize merges the suites and leaves out sources outside the workspace", () => {
  const summary = summarize(LCOV, ROOT);
  assert.deepEqual(summary.total, {
    lines: { covered: 3, total: 6 },
    functions: { covered: 2, total: 3 },
  });
  assert.deepEqual(
    summary.areas.map(({ name, lines }) => [name, lines]),
    [
      ["crates/server", { covered: 3, total: 4 }],
      ["frontend/src", { covered: 0, total: 2 }],
    ],
  );
  assert.deepEqual(
    summary.files.map(({ name }) => name),
    ["crates/server/src/main.rs", "frontend/src/views/Home.vue"],
  );
});

test("an area is a file's first two path components", () => {
  assert.equal(areaOf("crates/agent/src/lib.rs"), "crates/agent");
  assert.equal(areaOf("frontend/src/App.vue"), "frontend/src");
  assert.equal(areaOf("scripts/x.py"), "scripts");
  assert.equal(areaOf("build.rs"), "build.rs");
});

test("percentages are rounded down and an empty report reads as fully covered", () => {
  assert.equal(formatPercent({ covered: 9999, total: 10000 }), "99.9%");
  assert.equal(formatPercent({ covered: 1, total: 3 }), "33.3%");
  assert.equal(formatPercent({ covered: 0, total: 0 }), "100.0%");
});

test("the summary has the totals, an area table and a per-file table", () => {
  const markdown = renderSummary(summarize(LCOV, ROOT));
  assert.match(markdown, /\*\*50\.0%\*\* of lines and \*\*66\.6%\*\* of functions/);
  assert.match(markdown, /^\| \*\*Total\*\* \| 3 \/ 6 \| 50\.0% \| 2 \/ 3 \| 66\.6% \|$/m);
  assert.match(markdown, /^\| `crates\/server` \| 3 \/ 4 \| 75\.0% \| 2 \/ 2 \| 100\.0% \|$/m);
  assert.match(markdown, /<summary>Per file \(2 files\)<\/summary>/);
  assert.match(markdown, /^\| `frontend\/src\/views\/Home\.vue` \| 0 \/ 2 \| 0\.0% \| 0 \/ 1 \| 0\.0% \|$/m);
});

test("the genhtml tracefile uses repository paths and drops outside sources", () => {
  const tracefile = repoTracefile(LCOV, ROOT);
  const sources = tracefile.split("\n").filter((line) => line.startsWith("SF:"));
  assert.deepEqual(sources, [
    "SF:crates/server/src/main.rs",
    "SF:crates/server/src/main.rs",
    "SF:frontend/src/views/Home.vue",
  ]);
  assert.doesNotMatch(tracefile, /std_fn/);
  assert.equal(tracefile.split("\n").filter((line) => line === "end_of_record").length, 3);
});

test("the badge colour follows the coverage", () => {
  assert.equal(badgeColor(95), "#4c1");
  assert.equal(badgeColor(90), "#4c1");
  assert.equal(badgeColor(85), "#97ca00");
  assert.equal(badgeColor(72), "#a4a61d");
  assert.equal(badgeColor(65), "#dfb317");
  assert.equal(badgeColor(55), "#fe7d37");
  assert.equal(badgeColor(10), "#e05d44");
});

test("the badge is a self-contained SVG naming the coverage", () => {
  const svg = badgeSvg({ covered: 873, total: 1000 });
  assert.match(svg, /^<svg xmlns="http:\/\/www\.w3\.org\/2000\/svg" width="\d+" height="20"/);
  assert.match(svg, /aria-label="coverage: 87\.3%"/);
  assert.match(svg, />87\.3%<\/text>/);
  assert.match(svg, /fill="#97ca00"/);
  // Nothing is loaded from anywhere: the only URL is the SVG namespace.
  assert.deepEqual(svg.match(/https?:\/\/[^"]+/g), ["http://www.w3.org/2000/svg"]);
  assert.doesNotMatch(svg, /href=/);
});

test("the CLI appends the summary and writes the tracefile and badge", () => {
  const input = path.join(tmp, "final.info");
  const summary = path.join(tmp, "summary.md");
  const tracefile = path.join(tmp, "site.info");
  const badge = path.join(tmp, "site", "badge.svg");
  fs.writeFileSync(input, LCOV);
  fs.writeFileSync(summary, "earlier step\n");
  main(["--lcov", input, "--workspace", ROOT, "--summary", summary, "--tracefile", tracefile, "--badge", badge]);
  const written = fs.readFileSync(summary, "utf8");
  assert.ok(written.startsWith("earlier step\n## Coverage\n"));
  assert.match(fs.readFileSync(tracefile, "utf8"), /^SF:crates\/server\/src\/main\.rs$/m);
  assert.match(fs.readFileSync(badge, "utf8"), /aria-label="coverage: 50\.0%"/);
});

test("the CLI requires a tracefile", () => {
  assert.throws(() => main([]), /--lcov <tracefile> is required/);
});

test("lcov 2.2's numbered functions count once, called when any alias ran", () => {
  const content = [
    "SF:crates/shared/src/lib.rs",
    "FNL:0,3,9",
    "FNA:0,0,_RNvCs_generic_u8",
    "FNA:0,2,_RNvCs_generic_u16",
    "FNL:1,12",
    "FNA:1,0,_RNvCs_unused",
    "DA:3,2",
    "end_of_record",
    "SF:crates/shared/src/lib.rs",
    "FNL:0,12",
    "FNA:0,1,_RNvCs_unused",
    "DA:12,1",
    "end_of_record",
    "",
  ].join("\n");
  const { functions } = parseLcov(content);
  assert.deepEqual(
    [...functions.get("crates/shared/src/lib.rs")],
    [
      ["line 3", 2],
      ["line 12", 1],
    ],
  );
  assert.deepEqual(summarize(content, ROOT).total.functions, { covered: 2, total: 2 });
});
