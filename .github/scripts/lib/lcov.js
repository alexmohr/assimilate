// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Minimal LCOV reader - only what analyze-coverage-diff.js needs (per-file
// line hit counts and aggregate line totals), not a general-purpose parser.

const path = require("path");

// Maps an lcov `SF:` path to the repository-relative path GitHub reports for
// a PR's changed files, or null when the source isn't part of the repository.
//
// cargo-llvm-cov and the e2e backend report both write absolute paths under
// the CI workspace, so without this the per-line check looked every Rust file
// up under `crates/...` and never found it: new Rust lines went unchecked.
// (The frontend reports are already repository-relative - ci.yml rewrites
// them to `frontend/src/...` before merging.)
//
// Sources outside the workspace (the toolchain's own `/rustc/<hash>/library`
// files, which instrument whichever dependency thread-locals a given run
// happened to initialise) are dropped: they aren't this repository's code, so
// no change here can cover or uncover them.
function toRepoPath(sourcePath, workspaceRoot) {
  const normalized = path.posix.normalize(sourcePath);
  if (path.posix.isAbsolute(normalized)) {
    if (!workspaceRoot) return null;
    const root = `${path.posix.normalize(workspaceRoot).replace(/\/$/, "")}/`;
    return normalized.startsWith(root) ? normalized.slice(root.length) : null;
  }
  return normalized;
}

// The function name of an `FN:` record: `FN:<line>,<name>`, or with the end
// line `FN:<start>,<end>,<name>`.
function functionName(record) {
  const parts = record.split(",");
  const hasEndLine = parts.length > 2 && /^\d+$/.test(parts[1]);
  return parts.slice(hasEndLine ? 2 : 1).join(",");
}

// Functions come in two notations. The classic one names each function:
// `FN:<line>,<name>` and `FNDA:<calls>,<name>`. lcov 2.2 and later, which
// merges ci.yml's reports, numbers them within a record instead -
// `FNL:<index>,<start>[,<end>]` - and lists the calls of every alias (a
// generic's instantiations, say) as `FNA:<index>,<calls>,<name>`; a function
// any alias of which ran counts as called. Those are keyed by their start line
// so that the records of one file add up. `functionLines` maps a record's
// indices to those keys. Returns false for any other kind of line.
function readFunctionLine(line, calls, functionLines) {
  if (line.startsWith("FN:")) {
    const name = functionName(line.slice(3));
    if (!calls.has(name)) calls.set(name, 0);
  } else if (line.startsWith("FNDA:")) {
    const record = line.slice(5);
    const comma = record.indexOf(",");
    const name = record.slice(comma + 1);
    calls.set(name, (calls.get(name) || 0) + Number(record.slice(0, comma)));
  } else if (line.startsWith("FNL:")) {
    const [index, start] = line.slice(4).split(",");
    const key = `line ${start}`;
    functionLines.set(index, key);
    if (!calls.has(key)) calls.set(key, 0);
  } else if (line.startsWith("FNA:")) {
    const [index, count] = line.slice(4).split(",");
    const key = functionLines.get(index);
    if (key) calls.set(key, calls.get(key) + Number(count));
  } else {
    return false;
  }
  return true;
}

// Returns `{ files, functions, droppedLines }`, `files` being
// path -> Map(line -> hits) and `functions` path -> Map(function -> calls).
// Records for the same file (after `toRepoPath`) are summed line by line and
// function by function - a line or function any suite executed counts as
// covered, the same way `lcov --add-tracefile` merges the unit and e2e
// reports.
//
// `droppedLines` counts the instrumented lines whose source lies outside the
// repository, so a caller can tell "nothing outside the workspace" apart from
// "the workspace root was wrong and everything was thrown away".
function parseLcov(content, { workspaceRoot } = {}) {
  const files = new Map();
  const functions = new Map();
  let current = null;
  let currentFunctions = null;
  let functionLines = new Map();
  let skipping = false;
  let droppedLines = 0;

  for (const rawLine of content.split("\n")) {
    const line = rawLine.trim();
    if (line.startsWith("SF:")) {
      const repoPath = toRepoPath(line.slice(3), workspaceRoot);
      skipping = repoPath === null;
      current = skipping ? null : files.get(repoPath) || new Map();
      currentFunctions = skipping ? null : functions.get(repoPath) || new Map();
      if (current) files.set(repoPath, current);
      if (currentFunctions) functions.set(repoPath, currentFunctions);
      functionLines = new Map();
    } else if (currentFunctions && readFunctionLine(line, currentFunctions, functionLines)) {
      continue;
    } else if (line.startsWith("DA:")) {
      if (skipping) {
        droppedLines += 1;
        continue;
      }
      if (!current) continue;
      const [lineNoStr, hitsStr] = line.slice(3).split(",");
      const lineNo = Number(lineNoStr);
      const hits = Number(hitsStr);
      current.set(lineNo, (current.get(lineNo) || 0) + hits);
    } else if (line === "end_of_record") {
      current = null;
      currentFunctions = null;
      skipping = false;
    }
  }

  return { files, functions, droppedLines };
}

function totals(files) {
  let coveredLines = 0;
  let totalLines = 0;
  for (const lineHits of files.values()) {
    for (const hits of lineHits.values()) {
      totalLines += 1;
      if (hits > 0) coveredLines += 1;
    }
  }
  return {
    totalLines,
    coveredLines,
    percent: totalLines === 0 ? 100 : (coveredLines / totalLines) * 100,
  };
}

// Lines instrumented in both reports that `base` executed and `pr` did not.
// `counterpart(file, lineNo)` names where a base line lives in the PR's
// report - `{ file, lineNo }`, or null when the PR deleted it (or its file
// can't be lined up). Comparing only lines present on both sides is what
// lets a PR delete covered code without that reading as lost coverage, while
// a line that still exists but no test reaches any more is either a removed
// or weakened test, or reaching it depends on timing and needs a
// deterministic test (see #353).
function lostLines(base, pr, counterpart) {
  const lost = [];
  for (const [file, baseHits] of base) {
    for (const [lineNo, hits] of baseHits) {
      if (hits === 0) continue;
      const target = counterpart(file, lineNo);
      if (!target) continue;
      if (pr.get(target.file)?.get(target.lineNo) === 0) lost.push(target);
    }
  }
  return lost.sort((a, b) => a.file.localeCompare(b.file) || a.lineNo - b.lineNo);
}

module.exports = { parseLcov, totals, toRepoPath, lostLines };
