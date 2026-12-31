// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// The automated reviewer's only way to hand in a verdict (#733).
//
// claude-review.yml used to grant the reviewer `gh pr review:*` and
// `gh pr edit:*` directly. Both take any arguments: `gh pr edit N
// --add-label <anything>` on any PR, and `gh pr review N --body-file
// /proc/self/environ`, which posts the job's environment - GH_TOKEN
// included - to a public PR. The reviewer reads attacker-controlled text,
// so every argument it can pass has to be treated as attacker-chosen.
//
// This script replaces both grants and is split in two halves:
//
// 1. `recordVerdict` and `recordComment` (the CLI below) run inside the
//    reviewer's step. `recordComment` keeps one finding about one line of the
//    diff; `recordVerdict` hands in the review itself. It
//    accepts exactly one PR number - the one the workflow put in
//    REVIEW_PR_NUMBER - one of the two verdict labels, and a body read from
//    stdin or from a file inside `review-scratch/`. It talks to no API and
//    holds no token of its own: it only checks the arguments and writes the
//    verdict to REVIEW_VERDICT_DIR, outside the workspace.
//
//    The reviewer's inline comments used to be posted straight to the PR by an
//    MCP tool, with nothing looking at the text (#1122); they now take the
//    same way as the verdict.
//
// 2. `publishRecordedVerdict` runs in a later step, after "Restore scripts
//    from default branch" has put the trusted copy of this file back. It
//    reads the record, checks all of it again, and only then posts the
//    review and swaps the verdict label. Checking twice is deliberate: the
//    reviewer's step could in principle have overwritten this file or the
//    record, so nothing the first half decided is trusted by the second.

const fs = require("node:fs");
const path = require("node:path");
const { parseArgs } = require("node:util");

const { verdictArtifactName } = require("./lib/review-provenance.js");
const { REVIEW_VERDICT_LABELS, ensureLabelExists } = require("./sync-pr-labels.js");

// The only labels the reviewer may set, keyed by the exact name it passes.
// Setting one removes the other, so a verdict is always a swap.
const VERDICT_BY_LABEL = new Map(
  [REVIEW_VERDICT_LABELS.APPROVED, REVIEW_VERDICT_LABELS.CHANGES_REQUESTED].map((label) => [label.name, label]),
);

// The one directory a `--body-file` may point into, relative to the
// workspace. The reviewer has no tool that writes files, so in practice the
// body arrives on stdin; the directory exists so a body file can never be
// anything else on the machine.
const SCRATCH_DIR = "review-scratch";
const VERDICT_FILE = "verdict.json";
const COMMENTS_FILE = "comments.json";

// The first argument that turns the command into one inline comment.
const COMMENT_COMMAND = "comment";
const MAX_COMMENTS = 50;
const MAX_PATH_LENGTH = 500;

// GitHub rejects a review body over 65536 characters; stay clear of it.
const MAX_BODY_LENGTH = 60000;

// Text no review body ever needs to contain. These are the shapes of the
// credentials present in the review job: GitHub tokens (GITHUB_TOKEN is a
// `ghs_` token), the OAuth token the reviewer authenticates with, and the
// JWTs Actions hands every step (ACTIONS_RUNTIME_TOKEN, the OIDC request
// token). An environment dump also shows up as `NAME=value` lines for
// secret-looking names.
const SECRET_PATTERNS = [
  /\bgh[pousr]_[A-Za-z0-9]{20,}/,
  /\bgithub_pat_[A-Za-z0-9_]{20,}/,
  /\bsk-ant-[A-Za-z0-9_-]{10,}/,
  /\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\./,
  /\b[A-Z][A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|KEY)=\S{16,}/,
];

class VerdictError extends Error {}

// The PR number the reviewer passed, if and only if it is the one this run
// reviews. `fixed` is the workflow's REVIEW_PR_NUMBER.
function parseFixedPrNumber(given, fixed) {
  if (!/^[1-9]\d*$/.test(String(fixed ?? ""))) {
    throw new VerdictError("REVIEW_PR_NUMBER is not set to a PR number - this script only runs inside the review job.");
  }
  if (String(given ?? "") !== String(fixed)) {
    throw new VerdictError(`this run reviews PR #${fixed}; refusing a verdict for "${given}".`);
  }
  return Number(fixed);
}

// The verdict label for `name`, or an error naming the two allowed ones.
function parseVerdictLabel(name) {
  const label = VERDICT_BY_LABEL.get(name);
  if (!label) {
    throw new VerdictError(`"${name}" is not a verdict label; use one of: ${[...VERDICT_BY_LABEL.keys()].join(", ")}.`);
  }
  return label;
}

// The absolute path of a `--body-file` argument, once it is known to be a
// regular file inside `<workspace>/review-scratch/`. Refuses absolute paths
// (`/proc/self/environ`), any `..` segment, anything outside the scratch
// directory, and a symlink inside it that resolves elsewhere.
function resolveBodyFile(given, workspace) {
  if (typeof given !== "string" || given === "") {
    throw new VerdictError("--body-file needs a path.");
  }
  if (path.isAbsolute(given)) {
    throw new VerdictError(`--body-file must be a path under ${SCRATCH_DIR}/, not an absolute path.`);
  }
  if (given.split(/[\\/]+/).includes("..")) {
    throw new VerdictError("--body-file must not contain `..`.");
  }
  const scratch = path.resolve(workspace, SCRATCH_DIR);
  const candidate = path.resolve(workspace, given);
  if (!candidate.startsWith(`${scratch}${path.sep}`)) {
    throw new VerdictError(`--body-file must be a file under ${SCRATCH_DIR}/.`);
  }
  let real;
  try {
    real = fs.realpathSync(candidate);
  } catch {
    throw new VerdictError(`--body-file ${given} does not exist.`);
  }
  if (!real.startsWith(`${fs.realpathSync(scratch)}${path.sep}`) || !fs.statSync(real).isFile()) {
    throw new VerdictError(`--body-file ${given} is not a regular file under ${SCRATCH_DIR}/.`);
  }
  return real;
}

// The body, trimmed, once it is non-empty, within GitHub's limit and free of
// anything shaped like a credential.
function validateBody(body) {
  const text = typeof body === "string" ? body.trim() : "";
  if (text === "") {
    throw new VerdictError("the review body is empty - pass it on stdin or with --body-file.");
  }
  if (text.length > MAX_BODY_LENGTH) {
    throw new VerdictError(`the review body is ${text.length} characters; the limit is ${MAX_BODY_LENGTH}.`);
  }
  if (SECRET_PATTERNS.some((pattern) => pattern.test(text))) {
    throw new VerdictError("the review body contains something shaped like a credential; refusing to post it.");
  }
  return text;
}

// A record, fully validated: the same checks whichever half is asking.
function validateRecord(record, fixedPrNumber) {
  if (record === null || typeof record !== "object") {
    throw new VerdictError("the verdict record is not an object.");
  }
  return {
    pr: parseFixedPrNumber(record.pr, fixedPrNumber),
    label: parseVerdictLabel(record.label),
    body: validateBody(record.body),
  };
}

// One inline comment, fully validated: a file of the PR, a line of its new
// version and a body held to the same rules as the review's.
function validateComment(comment) {
  if (comment === null || typeof comment !== "object") {
    throw new VerdictError("an inline comment is not an object.");
  }
  const { path: file, line } = comment;
  const badPath =
    typeof file !== "string" ||
    file === "" ||
    file.length > MAX_PATH_LENGTH ||
    /[\0-\x1f`]/.test(file) ||
    path.isAbsolute(file) ||
    file.split("/").includes("..");
  if (badPath) {
    throw new VerdictError("an inline comment needs the path of a changed file, relative to the repository.");
  }
  if (SECRET_PATTERNS.some((pattern) => pattern.test(file))) {
    throw new VerdictError("the path contains something shaped like a credential; refusing to post it.");
  }
  if (!Number.isSafeInteger(line) || line < 1) {
    throw new VerdictError("an inline comment needs a line number of the new version of the file.");
  }
  return { path: file, line, body: validateBody(comment.body) };
}

// The inline comments kept in `verdictDir`, fully validated.
function readComments(verdictDir) {
  const file = path.join(path.dirname(verdictFilePath(verdictDir)), COMMENTS_FILE);
  if (!fs.existsSync(file)) return [];
  const comments = JSON.parse(fs.readFileSync(file, "utf-8"));
  if (!Array.isArray(comments) || comments.length > MAX_COMMENTS) {
    throw new VerdictError(`the inline comments are not a list of at most ${MAX_COMMENTS}.`);
  }
  return comments.map(validateComment);
}

function verdictFilePath(verdictDir) {
  if (typeof verdictDir !== "string" || !path.isAbsolute(verdictDir)) {
    throw new VerdictError("REVIEW_VERDICT_DIR is not set to an absolute path - this script only runs inside the review job.");
  }
  return path.join(verdictDir, VERDICT_FILE);
}

// The reviewer-facing half. Usage:
//
//   node .github/scripts/review-verdict.js <pr> <label> [--body-file review-scratch/<file>] < body
//
// `readStdin` is injected so tests need no real stdin. Returns the path the
// record was written to; throws VerdictError on any refusal.
function recordVerdict({ argv, env, workspace, readStdin }) {
  let parsed;
  try {
    parsed = parseArgs({
      args: argv,
      options: { "body-file": { type: "string" } },
      allowPositionals: true,
      strict: true,
    });
  } catch (err) {
    throw new VerdictError(`${err.message}. The only option is --body-file.`);
  }
  const { positionals, values } = parsed;
  if (positionals.length !== 2) {
    throw new VerdictError("expected exactly two arguments: <pr> <label>.");
  }
  const pr = parseFixedPrNumber(positionals[0], env.REVIEW_PR_NUMBER);
  const label = parseVerdictLabel(positionals[1]);
  const bodyFile = values["body-file"];
  const body =
    bodyFile === undefined ? readStdin() : fs.readFileSync(resolveBodyFile(bodyFile, workspace), "utf-8");
  const record = validateRecord({ pr, label: label.name, body }, env.REVIEW_PR_NUMBER);
  const file = verdictFilePath(env.REVIEW_VERDICT_DIR);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify({ pr: record.pr, label: record.label.name, body: record.body }));
  return file;
}

// Keeps one inline comment, which is posted along with the verdict. Usage:
//
//   node .github/scripts/review-verdict.js comment <pr> <path> <line> < body
//
// `argv` is what follows `comment`. Returns the path the comments are kept in.
function recordComment({ argv, env, readStdin }) {
  if (argv.length !== 3) {
    throw new VerdictError("expected exactly three arguments after comment: <pr> <path> <line>.");
  }
  const [pr, file, line] = argv;
  parseFixedPrNumber(pr, env.REVIEW_PR_NUMBER);
  const comment = validateComment({ path: file, line: Number(line), body: readStdin() });
  const comments = readComments(env.REVIEW_VERDICT_DIR);
  if (comments.length === MAX_COMMENTS) {
    throw new VerdictError(`there are already ${MAX_COMMENTS} inline comments; put the rest in the review body.`);
  }
  fs.mkdirSync(env.REVIEW_VERDICT_DIR, { recursive: true });
  const target = path.join(env.REVIEW_VERDICT_DIR, COMMENTS_FILE);
  fs.writeFileSync(target, JSON.stringify([...comments, comment]));
  return target;
}

// Posts the review with its inline comments. GitHub refuses the whole review
// (422) if one of them is on a line the diff does not show; the findings then
// go into the body, as far as they fit, rather than being lost.
async function createReview(github, review, comments) {
  if (comments.length === 0) {
    await github.rest.pulls.createReview(review);
    return;
  }
  try {
    await github.rest.pulls.createReview({
      ...review,
      comments: comments.map((comment) => ({ ...comment, side: "RIGHT" })),
    });
  } catch (err) {
    if (err.status !== 422) throw err;
    const body = [review.body, ...comments.map((c) => `**\`${c.path}:${c.line}\`**\n\n${c.body}`)].join("\n\n");
    await github.rest.pulls.createReview({ ...review, body: body.slice(0, MAX_BODY_LENGTH) });
  }
}

// The privileged half: posts a recorded verdict as a Comment-type review
// pinned to `headSha`, then swaps the verdict label. `onPublished` is told the
// name of the artifact that proves it (see lib/review-provenance.js). Returns whether
// anything was published. A missing record is a reviewer that reached no
// verdict; an invalid one is refused with a warning. Either way nothing is
// posted, and the "Sync claude-review-failed signal" step that runs next sees
// no review for this commit and marks the PR accordingly.
async function publishRecordedVerdict({
  github,
  core,
  owner,
  repo,
  prNumber,
  headSha,
  verdictDir,
  onPublished = () => {},
}) {
  const file = verdictFilePath(verdictDir);
  if (!fs.existsSync(file)) {
    core.info(`PR #${prNumber}: the reviewer recorded no verdict - nothing to publish.`);
    return false;
  }
  let record;
  let comments;
  try {
    record = validateRecord(JSON.parse(fs.readFileSync(file, "utf-8")), prNumber);
    comments = readComments(verdictDir);
  } catch (err) {
    if (!(err instanceof VerdictError) && !(err instanceof SyntaxError)) throw err;
    core.warning(`PR #${prNumber}: refusing the recorded verdict: ${err.message}`);
    return false;
  }

  const review = {
    owner,
    repo,
    pull_number: record.pr,
    commit_id: headSha,
    event: "COMMENT",
    body: record.body,
  };
  await createReview(github, review, comments);
  await ensureLabelExists(github, owner, repo, record.label);
  await github.rest.issues.addLabels({ owner, repo, issue_number: record.pr, labels: [record.label.name] });
  for (const other of VERDICT_BY_LABEL.values()) {
    if (other === record.label) continue;
    await github.rest.issues.removeLabel({ owner, repo, issue_number: record.pr, name: other.name }).catch((err) => {
      if (err.status !== 404) throw err;
    });
  }
  core.info(`PR #${prNumber}: published the reviewer's verdict (${record.label.name}).`);
  onPublished(verdictArtifactName(record.label.name, record.pr, headSha));
  return true;
}

module.exports = {
  VerdictError,
  VERDICT_BY_LABEL,
  SCRATCH_DIR,
  MAX_BODY_LENGTH,
  MAX_COMMENTS,
  parseFixedPrNumber,
  parseVerdictLabel,
  resolveBodyFile,
  validateBody,
  recordVerdict,
  recordComment,
  publishRecordedVerdict,
};

if (require.main === module) {
  try {
    const argv = process.argv.slice(2);
    const env = process.env;
    const readStdin = () => fs.readFileSync(0, "utf-8");
    if (argv[0] === COMMENT_COMMAND) {
      const file = recordComment({ argv: argv.slice(1), env, readStdin });
      console.log(`Recorded the comment in ${file}; the workflow publishes it with the verdict.`);
    } else {
      const workspace = env.GITHUB_WORKSPACE || process.cwd();
      const file = recordVerdict({ argv, env, workspace, readStdin });
      console.log(`Recorded the verdict in ${file}; the workflow publishes it once this step ends.`);
    }
  } catch (err) {
    if (!(err instanceof VerdictError)) throw err;
    console.error(`review-verdict: ${err.message}`);
    process.exitCode = 2;
  }
}
