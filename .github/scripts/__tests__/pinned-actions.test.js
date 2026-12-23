// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readdirSync, readFileSync } = require("node:fs");
const { join } = require("node:path");

/**
 * A tag can be moved to other code after it was reviewed, and these actions
 * run with write tokens and secrets, so every action from another repository
 * is pinned to a full commit SHA (#783).
 */
const GITHUB_DIR = join(__dirname, "..", "..");

/** The `uses:` references of a workflow or composite action, without comments. */
function usesRefs(yaml) {
  return [...yaml.matchAll(/^\s*(?:-\s+)?uses:\s*["']?([^\s"'#]+)/gm)].map((m) => m[1]);
}

/** Local actions and workflows (`./...`) come from the commit being run. */
function isPinned(ref) {
  return ref.startsWith("./") || /@[0-9a-f]{40}$/.test(ref);
}

const FILES = ["workflows", "actions"].flatMap((dir) =>
  readdirSync(join(GITHUB_DIR, dir), { recursive: true })
    .filter((name) => /\.ya?ml$/.test(name))
    .map((name) => join(dir, name)),
);

test("only a full commit SHA or a local path counts as pinned", () => {
  const sha = "0123456789abcdef0123456789abcdef01234567";
  const yaml = [
    `      - uses: owner/a@${sha} # v1`,
    "        uses: ./.github/actions/b",
    "      - uses: owner/c@v1",
    '        uses: "owner/d@main"',
    `        uses: owner/e@${sha.slice(0, 7)}`,
    "        # uses: owner/f@v1",
  ].join("\n");
  assert.deepEqual(
    usesRefs(yaml).filter((ref) => !isPinned(ref)),
    ["owner/c@v1", "owner/d@main", "owner/e@0123456"],
  );
});

test("every external action is pinned to a commit SHA", () => {
  const refs = FILES.flatMap((file) =>
    usesRefs(readFileSync(join(GITHUB_DIR, file), "utf-8")).map((ref) => ({ file, ref })),
  );
  // Guards the extraction: both directories must contribute references.
  for (const dir of ["workflows", "actions"]) {
    assert.ok(refs.some(({ file }) => file.startsWith(dir)), `no uses: found in .github/${dir}`);
  }
  assert.deepEqual(
    refs.filter(({ ref }) => !isPinned(ref)),
    [],
  );
});

test("the duplicate check keeps the v6 checkout for the PR head", () => {
  // v7 refuses fork PR code in a privileged workflow, so a routine bump of
  // this one pin would stop the check on every fork PR.
  const workflow = readFileSync(
    join(GITHUB_DIR, "workflows", "duplicate-code-check.yml"),
    "utf-8",
  );
  const [, step] = workflow.split("- name: Checkout PR head\n");
  assert.match(step.split("- name: ")[0], /uses: actions\/checkout@[0-9a-f]{40} # v6\b/);
});
