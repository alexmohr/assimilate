// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Reports the merged coverage (unit + e2e) of a CI run without any external
// service: a Markdown summary for the job summary page on every run, and, on
// `main`, the inputs of the report the docs site publishes under /coverage/ -
// a tracefile with repository-relative paths for `genhtml`, and a coverage
// badge drawn here as a self-contained SVG.
//
//   node .github/scripts/coverage-report.js --lcov final.info \
//     --workspace "$GITHUB_WORKSPACE" --summary "$GITHUB_STEP_SUMMARY" \
//     [--tracefile site.info] [--badge coverage-site/badge.svg]
//
// Run by ci.yml's "Coverage Report" job; pages.yml publishes the result.

const fs = require("fs");
const path = require("path");
const { parseArgs } = require("util");
const { parseLcov, totals, toRepoPath } = require("./lib/lcov");

// Covered/total of one kind of item (lines or functions).
function count(hitMaps) {
  const { coveredLines, totalLines } = totals(hitMaps);
  return { covered: coveredLines, total: totalLines };
}

function percent({ covered, total }) {
  return total === 0 ? 100 : (covered / total) * 100;
}

// One decimal, rounded down: 99.96% must not read as 100.0%.
function formatPercent(counts) {
  return `${(Math.floor(percent(counts) * 10) / 10).toFixed(1)}%`;
}

// The summary groups files by their first two path components - a crate
// (`crates/server`) or the frontend's source tree (`frontend/src`) - which
// keeps the table short enough to read at a glance.
function areaOf(file) {
  const parts = file.split("/");
  return parts.length > 2 ? parts.slice(0, 2).join("/") : parts[0];
}

function summarize(content, workspaceRoot) {
  const { files, functions } = parseLcov(content, { workspaceRoot });
  const entry = (paths) => ({
    lines: count(new Map(paths.map((p) => [p, files.get(p)]))),
    functions: count(new Map(paths.map((p) => [p, functions.get(p) || new Map()]))),
  });
  const paths = [...files.keys()].sort();
  const areas = new Map();
  for (const file of paths) {
    const area = areaOf(file);
    areas.set(area, [...(areas.get(area) || []), file]);
  }
  return {
    total: entry(paths),
    areas: [...areas].map(([name, areaFiles]) => ({ name, ...entry(areaFiles) })),
    files: paths.map((name) => ({ name, ...entry([name]) })),
  };
}

function row(name, { lines, functions }) {
  return (
    `| ${name} | ${lines.covered} / ${lines.total} | ${formatPercent(lines)} ` +
    `| ${functions.covered} / ${functions.total} | ${formatPercent(functions)} |`
  );
}

const TABLE_HEADER = [
  "| | Lines | Line coverage | Functions | Function coverage |",
  "| --- | ---: | ---: | ---: | ---: |",
];

function renderSummary(summary) {
  return [
    "## Coverage",
    "",
    `**${formatPercent(summary.total.lines)}** of lines and ` +
      `**${formatPercent(summary.total.functions)}** of functions are covered ` +
      "by the unit and end-to-end tests together.",
    "",
    ...TABLE_HEADER,
    row("**Total**", summary.total),
    ...summary.areas.map((area) => row(`\`${area.name}\``, area)),
    "",
    "<details>",
    `<summary>Per file (${summary.files.length} files)</summary>`,
    "",
    ...TABLE_HEADER,
    ...summary.files.map((file) => row(`\`${file.name}\``, file)),
    "",
    "</details>",
    "",
  ].join("\n");
}

// The tracefile with every source rewritten to its repository-relative path
// and everything outside the repository (the toolchain's own sources) left
// out, so `genhtml` run from the repository root lists the project's files
// only, under the paths people know them by.
function repoTracefile(content, workspaceRoot) {
  const out = [];
  let skipping = false;
  for (const rawLine of content.split("\n")) {
    const line = rawLine.trim();
    if (line.startsWith("SF:")) {
      const repoPath = toRepoPath(line.slice(3), workspaceRoot);
      skipping = repoPath === null;
      if (!skipping) out.push(`SF:${repoPath}`);
    } else if (line === "end_of_record") {
      if (!skipping) out.push(line);
      skipping = false;
    } else if (line && !skipping) {
      out.push(line);
    }
  }
  return `${out.join("\n")}\n`;
}

// The usual badge colours, from red to bright green.
const BADGE_COLORS = [
  [90, "#4c1"],
  [80, "#97ca00"],
  [70, "#a4a61d"],
  [60, "#dfb317"],
  [50, "#fe7d37"],
  [0, "#e05d44"],
];

function badgeColor(value) {
  return BADGE_COLORS.find(([threshold]) => value >= threshold)[1];
}

// Approximate advance widths of 11px Verdana; `textLength` makes the text fit
// its box exactly whichever font the viewer substitutes.
function textWidth(text) {
  const widths = { ".": 4, "%": 12 };
  return Math.round([...text].reduce((sum, ch) => sum + (widths[ch] || 7), 0));
}

function badgeSvg(counts) {
  const label = "coverage";
  const value = formatPercent(counts);
  const labelText = textWidth(label);
  const valueText = textWidth(value);
  const labelWidth = labelText + 10;
  const valueWidth = valueText + 10;
  const width = labelWidth + valueWidth;
  const color = badgeColor(percent(counts));
  const text = (x, content, length) =>
    `<text x="${x}" y="14" textLength="${length}" lengthAdjust="spacing">${content}</text>`;
  return [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="20" role="img" aria-label="${label}: ${value}">`,
    `<title>${label}: ${value}</title>`,
    '<linearGradient id="s" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/><stop offset="1" stop-opacity=".1"/></linearGradient>',
    `<clipPath id="r"><rect width="${width}" height="20" rx="3" fill="#fff"/></clipPath>`,
    '<g clip-path="url(#r)">',
    `<rect width="${labelWidth}" height="20" fill="#555"/>`,
    `<rect x="${labelWidth}" width="${valueWidth}" height="20" fill="${color}"/>`,
    `<rect width="${width}" height="20" fill="url(#s)"/>`,
    "</g>",
    '<g fill="#fff" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">',
    text(5, label, labelText),
    text(labelWidth + 5, value, valueText),
    "</g>",
    "</svg>",
    "",
  ].join("\n");
}

function writeFile(file, content) {
  fs.mkdirSync(path.dirname(path.resolve(file)), { recursive: true });
  fs.writeFileSync(file, content);
}

function main(argv) {
  const { values } = parseArgs({
    args: argv,
    options: {
      lcov: { type: "string" },
      workspace: { type: "string" },
      summary: { type: "string" },
      tracefile: { type: "string" },
      badge: { type: "string" },
    },
  });
  if (!values.lcov) throw new Error("--lcov <tracefile> is required");
  const content = fs.readFileSync(values.lcov, "utf8");
  const workspaceRoot = values.workspace || process.cwd();
  const summary = summarize(content, workspaceRoot);
  const markdown = renderSummary(summary);
  if (values.summary) fs.appendFileSync(values.summary, markdown);
  else process.stdout.write(markdown);
  if (values.tracefile) writeFile(values.tracefile, repoTracefile(content, workspaceRoot));
  if (values.badge) writeFile(values.badge, badgeSvg(summary.total.lines));
}

if (require.main === module) main(process.argv.slice(2));

module.exports = {
  areaOf,
  badgeColor,
  badgeSvg,
  formatPercent,
  main,
  renderSummary,
  repoTracefile,
  summarize,
};
