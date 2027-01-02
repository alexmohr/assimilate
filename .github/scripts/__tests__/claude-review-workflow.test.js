// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");

/**
 * The review workflow's prompt and its allowlist have to agree.
 *
 * Every no-verdict review failure this repo has recorded (#351, #399, #425,
 * #441, #469, #513) is the same shape: the prompt sends the reviewer after
 * something the allowlist does not let it reach, the turn budget goes on
 * permission denials, and the run exits cleanly with no verdict. Nothing in
 * CI can see that - the action reports `is_error: false` - so the checks
 * below pin the parts of that agreement a future edit could silently break.
 */
const WORKFLOW = readFileSync(
  join(__dirname, "..", "..", "workflows", "claude-review.yml"),
  "utf-8",
);

function allowedTools() {
  const match = WORKFLOW.match(/--allowedTools "([^"]+)"/);
  assert.ok(match, "claude-review.yml no longer passes --allowedTools");
  return match[1].split(",").map((entry) => entry.trim());
}

test("the diff is written to the one path the prompt reads it from", () => {
  // The step writes it and the prompt names it, in two places that cannot be
  // kept in sync by anything but this check. A rename on one side alone sends
  // the reviewer to a file that does not exist - which degrades to the
  // shell-out path the fallback names, i.e. exactly the failure being fixed.
  // `.part` is the step's own scratch file - the same destination mid-write,
  // not a second one the prompt could be pointed at - so it is not a
  // disagreement between the two sides this check exists to keep in sync.
  const paths = [...WORKFLOW.matchAll(/review-input\/[\w.-]+/g)]
    .map((m) => m[0])
    .filter((path) => !path.endsWith(".part"));
  assert.ok(
    paths.length >= 2,
    "expected the diff path in both the step and the prompt",
  );
  assert.equal(
    new Set(paths).size,
    1,
    `the step and the prompt name different diff paths: ${[...new Set(paths)].join(", ")}`,
  );
});

test("the reviewer can read that file with a tool it actually has", () => {
  // `Read` is what makes writing the diff to disk work at all: it pages a
  // long file natively, with no pipe and no redirect for the permission
  // layer to deny.
  assert.ok(
    allowedTools().includes("Read"),
    "Read is what the prompt tells it to use",
  );
});

test("no tool that can write outside the workflow's own control is granted", () => {
  // The diff moved onto disk so the reviewer would not need a write
  // primitive - not so it could be given one. A review only ever reads.
  const granted = allowedTools();
  for (const tool of [
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
  ]) {
    assert.ok(
      !granted.includes(tool),
      `${tool} must not be in the review allowlist`,
    );
  }
});

test("a failure fetching the diff cannot strand the PR without a verdict comment", () => {
  // The "Sync claude-review-failed signal" step is what labels and comments
  // a review that produced nothing. A hard failure in the diff step would
  // skip it, putting the PR back in the silent `needs review` state that
  // step exists to prevent - so the diff step tolerates its own failure and
  // the prompt carries a fallback.
  const step = WORKFLOW.slice(
    WORKFLOW.indexOf("- name: Materialize the PR diff for the reviewer"),
    WORKFLOW.indexOf("- name: Run Claude review"),
  );
  assert.ok(step.length > 0, "the diff step must run before the review step");
  assert.match(step, /continue-on-error: true/);
  assert.match(WORKFLOW, /If `review-input\/pr\.diff` is missing/);
});

/**
 * A step's shell script, dedented so it can be run as-is.
 *
 * Read by indentation rather than matched with a regex: the script contains
 * `#` comment lines, and any pattern that treats a comment as the end of the
 * block silently returns a truncated script - which would then "pass" the
 * checks below by never reaching the code they are about. Asserting the
 * extract still contains the command is the guard against that.
 */
function stepScript(stepName) {
  const lines = WORKFLOW.split("\n");
  const start = lines.findIndex((line) => line.includes(`- name: ${stepName}`));
  assert.ok(start >= 0, `no step named ${stepName}`);

  let runAt = -1;
  for (let i = start + 1; i < lines.length; i++) {
    if (/^\s+- name: /.test(lines[i])) break;
    if (/^\s+run: \|\s*$/.test(lines[i])) {
      runAt = i;
      break;
    }
  }
  assert.ok(runAt > start, `step ${stepName} has no literal run block`);

  const keyIndent = lines[runAt].search(/\S/);
  const body = [];
  for (let i = runAt + 1; i < lines.length; i++) {
    if (lines[i].trim() === "") {
      body.push("");
      continue;
    }
    if (lines[i].search(/\S/) <= keyIndent) break;
    body.push(lines[i]);
  }

  const indent = Math.min(
    ...body.filter((l) => l !== "").map((l) => l.search(/\S/)),
  );
  return body.map((line) => (line === "" ? "" : line.slice(indent))).join("\n");
}

/**
 * Runs the diff step's own script with `gh` stubbed out, in a scratch
 * directory, and hands the assertions that directory.
 *
 * Running the script is the point: a check that the YAML contains an `mv`
 * would pass on a script that never reaches it. The extract is asserted to
 * still contain the command for the same reason - an extraction bug would
 * otherwise turn these into tests that pass by doing nothing.
 */
function withDiffStep(ghStub, assertions) {
  const script = stepScript("Materialize the PR diff for the reviewer");
  assert.match(
    script,
    /gh pr diff/,
    "the extracted script is not the diff step",
  );

  const dir = mkdtempSync(join(tmpdir(), "review-diff-"));
  try {
    const bin = join(dir, "bin");
    mkdirSync(bin);
    writeFileSync(join(bin, "gh"), ghStub);
    chmodSync(join(bin, "gh"), 0o755);

    execFileSync("bash", ["-eo", "pipefail", "-c", script], {
      cwd: dir,
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        PR_NUMBER: "1",
      },
      stdio: "ignore",
    });

    assertions(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("a gh failure leaves no diff file behind for the reviewer to trust", () => {
  // The failure this guards is quiet: bash truncates a redirect target before
  // the command runs, so `gh > pr.diff` that dies part way leaves an empty or
  // partial file. Present-but-empty does not match the prompt's "is missing"
  // fallback, so the reviewer would read "no changes" and review a PR it
  // never saw - a wrong verdict wearing the shape of a normal one.
  const stubs = [
    // Dies part way through, after writing some of the diff.
    '#!/bin/sh\nprintf "diff --git a/x b/x\\n--- a/x\\n"\nexit 1\n',
    // Dies immediately, writing nothing.
    "#!/bin/sh\nexit 1\n",
  ];

  for (const stub of stubs) {
    withDiffStep(stub, (dir) => {
      assert.equal(
        existsSync(join(dir, "review-input", "pr.diff")),
        false,
        "a failed gh must leave no pr.diff, so the prompt's is-missing fallback fires",
      );
    });
  }
});

test("a successful fetch still puts the diff where the prompt looks", () => {
  withDiffStep('#!/bin/sh\nprintf "diff --git a/x b/x\\n"\n', (dir) => {
    assert.match(
      readFileSync(join(dir, "review-input", "pr.diff"), "utf-8"),
      /^diff --git/,
    );
    // The scratch file must not survive: the reviewer is told to read one
    // path, and a leftover sibling is one more thing to explain.
    assert.equal(existsSync(join(dir, "review-input", "pr.diff.part")), false);
  });
});

test("the reviewer's step adds no GitHub token and the allowlist grants no gh", () => {
  // The reviewer used to fall back to `gh pr diff | head` and read the
  // title and description with `gh pr view`, so its step carried a GH_TOKEN.
  // Everything it read that way is now written to disk by the materialize
  // step, so neither the token nor any `gh` command is needed. (The action
  // still exports its own github_token to Claude's environment - see the
  // workflow's note - which is why no `gh` may come back in either.)
  const review = WORKFLOW.slice(
    WORKFLOW.indexOf("- name: Run Claude review"),
    WORKFLOW.indexOf("          claude_code_oauth_token:"),
  );
  assert.match(review, /^ +env:$/m, "the extract is not the review step's env");
  assert.doesNotMatch(review, /^ +GH_TOKEN:/m, "the review step sets GH_TOKEN");
  assert.doesNotMatch(review, /^ +GITHUB_TOKEN:/m, "the review step sets GITHUB_TOKEN");

  for (const entry of allowedTools()) {
    assert.doesNotMatch(entry, /^Bash\(gh\b/, `${entry} grants a gh command`);
  }
  const prompt = WORKFLOW.slice(WORKFLOW.indexOf("          prompt: |"));
  assert.doesNotMatch(prompt, /`gh pr (diff|view)\b/, "the prompt still sends the reviewer to gh");
});

/**
 * The workflow's jobs, keyed by job id, each as the raw text of its block.
 *
 * Text, not parsed YAML: this directory has no YAML dependency and these
 * checks only need to know which job a line belongs to. Jobs sit at exactly
 * two spaces of indentation under `jobs:`, which is all the split relies on.
 */
function jobs() {
  const body = WORKFLOW.slice(WORKFLOW.indexOf("\njobs:\n") + "\njobs:\n".length);
  const result = {};
  let current = null;
  for (const line of body.split("\n")) {
    const header = line.match(/^ {2}([\w-]+):\s*$/);
    if (header) {
      current = header[1];
      result[current] = "";
      continue;
    }
    if (current) result[current] += `${line}\n`;
  }
  return result;
}

/** The text of a job's own `permissions:` block, or null when it has none. */
function jobPermissions(job) {
  const match = job.match(/^ {4}permissions:\n((?: {6}.*\n| *#.*\n)+)/m);
  return match ? match[1] : null;
}

function jobName(job) {
  const match = job.match(/^ {4}name: (.+)$/m);
  assert.ok(match, "every job has a name");
  return match[1].trim();
}

test("only the job that merges is granted contents:write (#506)", () => {
  // The review job runs the reviewer over a fork PR's diff, title and
  // description with GITHUB_TOKEN in its environment. A token there that
  // can write contents is one prompt injection from a pushed branch, tag or
  // merge - so the workflow default stays read and the grant lives on the
  // one job that processes no untrusted content.
  const topLevel = WORKFLOW.slice(0, WORKFLOW.indexOf("\njobs:\n"));
  assert.match(topLevel, /^ {2}contents: read$/m, "workflow-level contents must stay read");
  assert.doesNotMatch(topLevel, /^ {2}contents: write$/m);

  const all = jobs();
  assert.ok(all.review && all.resync, "expected both the review and resync jobs");
  for (const [id, job] of Object.entries(all)) {
    const permissions = jobPermissions(job) ?? "";
    const grantsWrite = /^ {6}contents: write$/m.test(permissions);
    assert.equal(grantsWrite, id === "resync", `job ${id} contents:write grant`);
  }
});

test("the merging job runs no reviewer and loads only trusted scripts", () => {
  const job = jobs().resync;
  assert.doesNotMatch(job, /claude-code-action/, "no reviewer may run under the write token");
  assert.doesNotMatch(job, /review-input/, "no PR diff belongs in the merging job");
  const checkouts = [...job.matchAll(/uses: actions\/checkout@\S+(?: # \S+)?\n((?: {8,}.*\n)+)/g)];
  assert.equal(checkouts.length, 1, "expected exactly one checkout in the merging job");
  assert.match(checkouts[0][1], /ref: \$\{\{ github\.event\.repository\.default_branch \}\}/);
  assert.match(job, /require\(`\$\{process\.env\.GITHUB_WORKSPACE\}\/\.github\/scripts\/sync-pr-labels\.js`\)/);
});

test("the merging job runs exactly when the post-review step it replaced did", () => {
  // That step ran only when the review actually executed, and - its `if:`
  // carrying no status function - only when every earlier step succeeded,
  // which `needs: review` reproduces. The review step itself is
  // continue-on-error, so a failed review still re-syncs.
  const { review, resync } = jobs();
  assert.match(resync, /^ {4}needs: review$/m);
  assert.match(resync, /^ {4}if: needs\.review\.outputs\.run_claude == 'true'$/m);
  assert.doesNotMatch(resync, /always\(\)|failure\(\)|cancelled\(\)/);
  assert.match(review, /^ {6}pr_number: \$\{\{ steps\.resolve\.outputs\.pr_number \}\}$/m);
  assert.match(review, /^ {6}run_claude: \$\{\{ steps\.precheck\.outputs\.run_claude \}\}$/m);
  assert.match(resync, /needs\.review\.outputs\.pr_number/);
});

test("no checkout leaves a token behind in .git/config", () => {
  const checkouts = [...WORKFLOW.matchAll(/uses: actions\/checkout@\S+(?: # \S+)?\n((?: {8,}.*\n)+)/g)];
  assert.ok(checkouts.length >= 3, "expected the review, restore and resync checkouts");
  for (const [, inputs] of checkouts) {
    assert.match(inputs, /persist-credentials: false/);
  }
});

test("every job of this workflow is excluded from its own completeness checks", () => {
  // Both sync calls look at every check run on the PR's head and treat an
  // unfinished one as "not ready". A job of this same workflow missing from
  // either list would be waited on by the run it belongs to.
  const names = Object.values(jobs()).map(jobName);
  const { SELF_CHECK_NAMES } = require("../pre-review-checks.js");
  const resyncList = jobs().resync.match(/selfCheckNames: (\[[^\]]*\])/);
  assert.ok(resyncList, "the resync job no longer passes selfCheckNames");
  const resyncNames = JSON.parse(resyncList[1]);
  for (const name of names) {
    assert.ok(SELF_CHECK_NAMES.includes(name), `pre-review-checks.js does not exclude "${name}"`);
    assert.ok(resyncNames.includes(name), `the resync job does not exclude "${name}"`);
  }
});

test("the PR is checked out where the prompt points, never at the workspace root", () => {
  // On PR #613 the reviewer had no PR source on disk, spent its denied
  // commands trying to fetch the head commit, and exited with no verdict. The
  // checkout fixes that only if the prompt names the directory it lands in.
  // It must stay out of the root: Claude Code loads project settings, hooks
  // included, from its working directory, so a PR's own .claude/settings.json
  // there could run a command while the job holds its tokens.
  const step = WORKFLOW.match(
    /- name: Check out the PR head for the reviewer\n([\s\S]*?)\n\n/,
  );
  assert.ok(step, "the PR-head checkout step is gone");
  assert.match(step[1], /ref: \$\{\{ steps\.head\.outputs\.sha \}\}/);
  const path = step[1].match(/^\s+path: (\S+)$/m);
  assert.ok(path, "the PR-head checkout has no path, so it lands at the root");
  assert.notEqual(path[1].replace(/\/+$/, ""), ".");
  assert.ok(
    WORKFLOW.includes(`\`${path[1]}/\``),
    `the prompt does not point the reviewer at ${path[1]}/`,
  );
  for (const tool of ["Read", "Grep", "Glob"]) {
    assert.ok(allowedTools().includes(tool), `${tool} is not allowed`);
  }
});

test("the PR's files are cleaned away before the privileged steps", () => {
  // "Restore scripts from default branch" relies on checkout's default
  // clean: true to remove the PR checkout along with anything else the
  // review left behind.
  const restore = WORKFLOW.match(
    /- name: Restore scripts from default branch\n([\s\S]*?)\n\n/,
  );
  assert.ok(restore, "the restore step is gone");
  assert.doesNotMatch(restore[1], /clean: false/);
  assert.ok(
    WORKFLOW.indexOf("- name: Check out the PR head for the reviewer") <
      WORKFLOW.indexOf("- name: Restore scripts from default branch"),
    "the restore step no longer runs after the PR checkout",
  );
});

test("the reviewer cannot hand its review to background work", () => {
  // On PR #613 the reviewer started four background subagents, ended its
  // turn waiting for them, and the run finished with no verdict. Background
  // tasks off makes every subagent run in the foreground.
  const step = WORKFLOW.match(/- name: Run Claude review\n([\s\S]*?)\n {8}with:/);
  assert.ok(step, "the review step is gone");
  assert.match(step[1], /^\s+CLAUDE_CODE_DISABLE_BACKGROUND_TASKS: "1"$/m);
});

// #733: the reviewer reads attacker-controlled PR content, so it must hold no
// command that writes to GitHub with arbitrary arguments, and nothing whose
// whole job is printing a file.
const VERDICT_TOOL = "Bash(node .github/scripts/review-verdict.js:*)";

function step(name) {
  const start = WORKFLOW.indexOf(`- name: ${name}\n`);
  assert.ok(start >= 0, `no step named ${name}`);
  const next = WORKFLOW.indexOf("\n      - name: ", start + 1);
  return WORKFLOW.slice(start, next < 0 ? undefined : next);
}

test("the reviewer has no raw gh write command and no cat", () => {
  const granted = allowedTools();
  for (const entry of granted) {
    assert.doesNotMatch(entry, /^Bash\(gh pr (review|edit|comment|merge|close|ready)\b/, entry);
    assert.doesNotMatch(entry, /^Bash\(gh (api|issue|label|release|repo|secret|auth)\b/, entry);
    assert.doesNotMatch(entry, /^Bash\(cat\b/, entry);
  }
  assert.ok(granted.includes(VERDICT_TOOL), "the verdict wrapper replaces them");
  assert.ok(existsSync(join(__dirname, "..", "review-verdict.js")), "and the wrapper exists");
});

test("the prompt hands in the verdict through the wrapper it is granted", () => {
  const prompt = step("Run Claude review");
  const command = prompt.match(/^ +(node \.github\/scripts\/review-verdict\.js) (\$\{\{ [^}]+ \}\}) (\S+) <<'(\w+)'$/m);
  assert.ok(command, "the prompt no longer shows the verdict command");
  assert.equal(command[2], "${{ steps.resolve.outputs.pr_number }}");
  assert.ok(VERDICT_TOOL.startsWith(`Bash(${command[1]}`));
  assert.match(prompt, new RegExp(`^ +${command[4]}$`, "m"), "the heredoc is closed");
  for (const label of ["claude-approved", "claude-changes-requested"]) {
    assert.ok(prompt.includes(`\`${label}\``), `the prompt does not name ${label}`);
  }
  assert.doesNotMatch(prompt, /`gh pr (review|edit) \$\{\{/, "the prompt still sends it to gh pr review/edit");
});

test("the wrapper's fixed inputs come from the workflow, not the reviewer", () => {
  const review = step("Run Claude review");
  assert.match(review, /^ +REVIEW_PR_NUMBER: \$\{\{ steps\.resolve\.outputs\.pr_number \}\}$/m);
  const dir = review.match(/^ +REVIEW_VERDICT_DIR: (.+)$/m);
  assert.ok(dir, "the review step does not set REVIEW_VERDICT_DIR");
  // Outside the workspace, which the restore step cleans before publishing.
  assert.match(dir[1], /^\$\{\{ runner\.temp \}\}\//);

  const publish = step("Publish the reviewer's verdict");
  assert.ok(publish.includes(`REVIEW_VERDICT_DIR: ${dir[1]}`), "publish reads a different directory");
  assert.match(publish, /HEAD_SHA: \$\{\{ steps\.head\.outputs\.sha \}\}/);
});

test("the verdict is published by the trusted script, before the failed-signal check", () => {
  const order = [
    "- name: Run Claude review",
    "- name: Restore scripts from default branch",
    "- name: Publish the reviewer's verdict",
    "- name: Sync claude-review-failed signal",
  ].map((name) => WORKFLOW.indexOf(name));
  assert.ok(order.every((i) => i >= 0), "a step is missing");
  assert.deepEqual([...order].sort((a, b) => a - b), order, "steps are out of order");

  const publish = step("Publish the reviewer's verdict");
  assert.match(publish, /require\(`\$\{process\.env\.GITHUB_WORKSPACE\}\/\.github\/scripts\/review-verdict\.js`\)/);
  // An API failure must not skip the failed-signal step after it.
  assert.match(publish, /continue-on-error: true/);
  assert.match(publish, /if: steps\.precheck\.outputs\.run_claude == 'true'/);
});

test("the reviewer's read tools are kept away from the job's credentials", () => {
  const match = WORKFLOW.match(/--disallowedTools "([^"]+)"/);
  assert.ok(match, "claude-review.yml no longer passes --disallowedTools");
  const denied = match[1].split(",").map((entry) => entry.trim());
  for (const entry of ["Read(//proc/**)", "Read(//sys/**)", "Read(/${{ runner.temp }}/**)"]) {
    assert.ok(denied.includes(entry), `${entry} is not denied`);
  }
});

/**
 * Runs the materialize step with a `gh` stub that answers each call the way
 * the real one would - the diff, the title, the description or the file
 * list, picked by its arguments - from fixture files, so the fixtures can
 * hold any byte without being quoted into the stub.
 */
function withMetadataStep(fixtures, assertions) {
  const fixtureDir = mkdtempSync(join(tmpdir(), "review-meta-fixture-"));
  try {
    const path = (name) => join(fixtureDir, name);
    for (const [name, content] of Object.entries(fixtures)) {
      writeFileSync(path(name), content);
    }
    // A fixture that is not given makes that call fail, as `gh` does.
    const answer = (name) => (name in fixtures ? `cat '${path(name)}'` : "exit 1");
    const stub = [
      "#!/bin/sh",
      'case "$*" in',
      `  *"--json title"*) ${answer("title")} ;;`,
      `  *"--json body"*) ${answer("body")} ;;`,
      `  *--name-only*) ${answer("files")} ;;`,
      `  *) ${answer("diff")} ;;`,
      "esac",
      "",
    ].join("\n");
    withDiffStep(stub, (dir) => assertions(dir, fixtureDir));
  } finally {
    rmSync(fixtureDir, { recursive: true, force: true });
  }
}

const META_FILES = ["title.txt", "body.md", "files.txt"];

test("the PR's title, description and file list are written where the prompt reads them", () => {
  const prompt = step("Run Claude review");
  const script = stepScript("Materialize the PR diff for the reviewer");
  for (const file of META_FILES) {
    assert.ok(script.includes(`write_meta ${file} gh `), `the step does not write ${file}`);
    assert.ok(prompt.includes(`\`review-meta/${file}\``), `the prompt does not name review-meta/${file}`);
  }

  withMetadataStep(
    {
      diff: "diff --git a/x b/x\n",
      title: "Fix the thing\n",
      body: "Fixes #1.\n\nMore words.\n",
      files: "crates/a.rs\nfrontend/b.ts\n",
    },
    (dir) => {
      const read = (file) => readFileSync(join(dir, "review-meta", file), "utf-8");
      assert.equal(read("title.txt"), "Fix the thing\n");
      assert.equal(read("body.md"), "Fixes #1.\n\nMore words.\n");
      assert.equal(read("files.txt"), "crates/a.rs\nfrontend/b.ts\n");
      for (const file of META_FILES) {
        assert.equal(existsSync(join(dir, "review-meta", `${file}.part`)), false, `${file}.part survived`);
      }
    },
  );
});

test("an untrusted title and description land in their files verbatim and are never run", () => {
  // The title and description are the PR author's text. Every shell
  // construct that would run something if it were expanded - command
  // substitution, backticks, `;`, `&&`, a pipe, a redirect, a variable -
  // must come out of the step as the same bytes, with nothing executed.
  const hostile = (tag) =>
    [
      `$(touch pwned-${tag}-subst)`,
      `\`touch pwned-${tag}-tick\``,
      `; touch pwned-${tag}-semi`,
      `&& touch pwned-${tag}-and | tee pwned-${tag}-pipe > pwned-${tag}-redirect`,
      `"$HOME" '$PR_NUMBER' \${GITHUB_REPOSITORY} \\ ' " \t end`,
      "",
    ].join("\n");
  const title = hostile("title");
  const body = hostile("body");

  withMetadataStep(
    { diff: "diff --git a/x b/x\n", title, body, files: "x\n" },
    (dir, fixtureDir) => {
      assert.equal(readFileSync(join(dir, "review-meta", "title.txt"), "utf-8"), title);
      assert.equal(readFileSync(join(dir, "review-meta", "body.md"), "utf-8"), body);
      for (const where of [dir, join(dir, "review-meta"), fixtureDir]) {
        const ran = readdirSync(where).filter((name) => name.startsWith("pwned-"));
        assert.deepEqual(ran, [], `the step ran part of the PR's text in ${where}`);
      }
    },
  );

  // And the text never reaches the prompt or a shell by expression: the
  // workflow only ever names the files.
  assert.doesNotMatch(WORKFLOW, /github\.event\.pull_request\.(title|body)/);
});

test("a failed metadata fetch leaves no partial file and never costs the diff", () => {
  withMetadataStep({ diff: "diff --git a/x b/x\n", files: "x\n" }, (dir) => {
    assert.match(readFileSync(join(dir, "review-input", "pr.diff"), "utf-8"), /^diff --git/);
    assert.equal(readFileSync(join(dir, "review-meta", "files.txt"), "utf-8"), "x\n");
    for (const file of ["title.txt", "body.md"]) {
      assert.equal(existsSync(join(dir, "review-meta", file)), false, `${file} written from a failed gh`);
      assert.equal(existsSync(join(dir, "review-meta", `${file}.part`)), false, `${file}.part survived`);
    }
  });
});

test("without the diff the reviewer is told to give no verdict", () => {
  // No `gh` fallback is left, so a missing diff must end the review rather
  // than send the reviewer looking for another way in; the failed-signal
  // step then reports the missing review on the PR.
  const prompt = step("Run Claude review");
  const missing = prompt.slice(prompt.indexOf("If `review-input/pr.diff` is missing"));
  assert.match(missing.slice(0, 400), /do not run `review-verdict\.js`/);
  assert.match(missing.slice(0, 400), /could not read the diff/);
});

test("what a comment can influence reaches a script as data, not as code", () => {
  // An expression inside `script:` is pasted into the source before it runs.
  // The error quotes the comment and the number can come from a dispatch
  // payload, so both have to arrive through the environment.
  const spliced = [
    ...WORKFLOW.matchAll(
      /"\$\{\{ steps\.resolve\.outputs\.(error|pr_number) \}\}"/g,
    ),
  ].map((m) => m[0]);
  assert.deepEqual(spliced, []);
  assert.match(WORKFLOW, /body: process\.env\.RESOLVE_ERROR,/);
});

test("the reviewer's only shell command is the verdict wrapper (#1122)", () => {
  assert.deepEqual(
    allowedTools().filter((entry) => entry.startsWith("Bash") || entry.startsWith("mcp__")),
    [VERDICT_TOOL],
  );
  assert.match(step("Run Claude review"), /^ +CLAUDE_CODE_SUBPROCESS_ENV_SCRUB: "1"$/m);
  assert.doesNotMatch(WORKFLOW, /^ +id-token:/m);
});

test("the prompt records an inline comment through the wrapper (#1122)", () => {
  const prompt = step("Run Claude review");
  const command = prompt.match(/^ +node \.github\/scripts\/review-verdict\.js comment (\$\{\{ [^}]+ \}\}) \S+ \d+ <<'(\w+)'$/m);
  assert.ok(command, "the prompt no longer shows the comment command");
  assert.equal(command[1], "${{ steps.resolve.outputs.pr_number }}");
  assert.match(prompt, new RegExp(`^ +${command[2]}$`, "m"), "the heredoc is closed");
});

test("a published verdict leaves a proof on its run (#1122)", () => {
  const publish = step("Publish the reviewer's verdict");
  assert.match(publish, /^ +id: publish$/m);
  assert.match(publish, /core\.setOutput\("artifact", artifact\)/);
  const file = publish.match(/^ +PROOF_FILE: (.+)$/m);
  assert.ok(file, "the publish step does not write the proof");
  const proof = step("Record that this run published the verdict");
  assert.match(proof, /if: steps\.publish\.outputs\.artifact != ''/);
  assert.match(proof, /name: \$\{\{ steps\.publish\.outputs\.artifact \}\}/);
  assert.ok(proof.includes(`path: ${file[1]}`), "another file is uploaded");
});

test("the reviewer's command gets the sandbox it is made to run in", () => {
  // CLAUDE_CODE_SUBPROCESS_ENV_SCRUB runs every command in a sandbox. Without
  // its packages each one fails, and a finished review is lost (#1035).
  const prepareAt = WORKFLOW.indexOf("- name: Prepare the sandbox for the reviewer's command");
  const reviewAt = WORKFLOW.indexOf("- name: Run Claude review");
  assert.ok(prepareAt > 0 && prepareAt < reviewAt, "the sandbox must be ready before the review");
  assert.match(WORKFLOW, /CLAUDE_CODE_SUBPROCESS_ENV_SCRUB: "1"/);
  assert.match(
    stepScript("Prepare the sandbox for the reviewer's command"),
    /^sudo apt-get install .*\bbubblewrap socat$/m,
  );
  // The sandbox puts an empty file in place of a missing package.json, and
  // Node does not start with one.
  assert.match(
    stepScript("Prepare the sandbox for the reviewer's command"),
    /^\[ -e package\.json \] \|\| echo '\{\}' > package\.json$/m,
  );
  // A review that cannot hand in its verdict is not worth starting, and the
  // step must not fail the job: a later step tells the PR that there is none.
  assert.match(WORKFLOW.slice(prepareAt, reviewAt), /^ +continue-on-error: true$/m);
  assert.match(WORKFLOW.slice(reviewAt), /^.*\n.*\n +if: .*steps\.sandbox\.outcome == 'success'$/m);
});

test("the sandbox lets the reviewer's command reach the verdict directory", () => {
  const dirs = [...WORKFLOW.matchAll(/^ +(?:REVIEW_VERDICT_DIR:|--add-dir) (.+)$/gm)].map((m) => m[1]);
  // Made, written by the reviewer, opened to its command, and read back.
  assert.equal(dirs.length, 4);
  assert.equal(new Set(dirs).size, 1, `different verdict directories: ${[...new Set(dirs)].join(", ")}`);
});
