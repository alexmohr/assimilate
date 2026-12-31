// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Pins the two decisions that stand between "the automation approved it" and
// "the automation merged it": how the AUTO_MERGE_ENABLED kill switch is read,
// and what auto-merge refuses to land on its own.

const assert = require("node:assert/strict");
const { test } = require("node:test");

const fs = require("node:fs");
const path = require("node:path");

const syncPrLabels = require("../sync-pr-labels.js");
const {
  autoMergeBlockedReason,
  autoMergeIfApproved,
  approvalIsCurrent,
  claudeVerdictCoversHead,
  approvalCoversThisHead,
  approvalCoversMergeHead,
  classifyPrAuthorTrust,
  hasGenuineApproval,
  PR_AUTHOR_TRUST,
  writerApprovalOf,
  LISTED_FILES_CAP,
  parseAutoMergeEnabled,
  resolveAutoMerge,
  touchesProtectedPaths,
  AUTO_MERGE_PROTECTED_PREFIXES,
  AUTO_MERGE_PROTECTED_CONFIG_DIRS,
  AUTO_MERGE_PROTECTED_BASENAMES,
  AUTO_MERGE_PROTECTED_DOT_TOP_LEVEL,
} = syncPrLabels;

function recordingCore() {
  const warnings = [];
  return { core: { warning: (message) => warnings.push(message) }, warnings };
}

test("kill_switch_defaults_to_enabled_when_unset", () => {
  const { core, warnings } = recordingCore();

  // A workflow expression renders a never-set variable as the empty string,
  // so these are the shapes "unset" actually arrives in.
  assert.equal(parseAutoMergeEnabled(undefined, core), true);
  assert.equal(parseAutoMergeEnabled(null, core), true);
  assert.equal(parseAutoMergeEnabled("", core), true);
  assert.deepEqual(warnings, [], "the documented default is not worth warning about");
});

test("kill_switch_treats_a_blank_but_present_value_as_a_mistake", () => {
  const { core, warnings } = recordingCore();

  // Filling the variable in with blanks is a typo, not a request for the
  // default, so it fails closed and says so - otherwise it reads as "unset"
  // and silently keeps merging.
  assert.equal(parseAutoMergeEnabled(" ", core), false);
  assert.equal(parseAutoMergeEnabled("\t", core), false);
  assert.equal(warnings.length, 2);
  // The raw value, not the trimmed one: `""` in the log would read exactly
  // like the unset case this deliberately is not.
  assert.match(warnings[0], /unrecognised value \(" "\)/);
});

test("kill_switch_recognises_both_value_sets", () => {
  const { core, warnings } = recordingCore();

  for (const on of ["true", "1", "yes", "on", "enabled", "TRUE", "  On  "]) {
    assert.equal(parseAutoMergeEnabled(on, core), true, `${on} should enable`);
  }
  for (const off of ["false", "0", "no", "off", "disabled", "FALSE", "  Off  "]) {
    assert.equal(parseAutoMergeEnabled(off, core), false, `${off} should disable`);
  }
  assert.deepEqual(warnings, []);
});

test("kill_switch_fails_closed_on_an_unrecognised_value", () => {
  const { core, warnings } = recordingCore();

  // The direction that matters: someone reaching for the kill switch and
  // fat-fingering it must not end up merging code unattended in silence.
  assert.equal(parseAutoMergeEnabled("disbaled", core), false);
  assert.equal(warnings.length, 1);
  assert.match(warnings[0], /unrecognised value/);
});

test("auto_merge_refuses_to_land_changes_to_the_rails", () => {
  // The rails are every file that defines or suppresses a CI gate, and each is
  // read from the PR's own head - so editing one takes effect on the very run
  // that decides whether that PR may merge. A PR editing any of them must wait
  // for a person, or the rails could widen themselves on the automation's own
  // approval. The two lists are asserted whole: a path silently dropped from
  // one is a gate that quietly becomes auto-mergeable again.
  assert.deepEqual(AUTO_MERGE_PROTECTED_PREFIXES, [
    ".github/",
    "lints/",
    "frontend/eslint-rules/",
    "scripts/",
  ]);
  assert.deepEqual(AUTO_MERGE_PROTECTED_CONFIG_DIRS, ["", "frontend/"]);
  assert.equal(AUTO_MERGE_PROTECTED_DOT_TOP_LEVEL, true);
  assert.deepEqual(AUTO_MERGE_PROTECTED_BASENAMES, ["Cargo.toml"]);

  for (const filename of [
    // .github/ - the analyzers, the workflows, and this script.
    ".github/scripts/analyze-coverage-diff.js",
    ".github/scripts/lib/lcov.js",
    ".github/scripts/sync-pr-labels.js",
    ".github/workflows/ci.yml",
    ".github/workflows/coverage-diff-check.yml",
    // lints/ and frontend/eslint-rules/ - the same no-string-control-flow rule
    // on each side, both built from the PR's own checkout.
    "lints/no_string_control_flow/src/lib.rs",
    "frontend/eslint-rules/no-string-literal-control-flow.js",
    // scripts/ - the entry points for the repo's local pre-commit hooks.
    "scripts/check-no-raw-sqlx-queries.sh",
    "scripts/no-typography-in-comments.py",
    // Repository-root config: every gate whose settings live at the top level
    // reads them from the PR's head, so loosening one lands green on the same
    // run that loosened it.
    "Cargo.toml",
    "deny.toml",
    ".jscpd.json",
    ".pre-commit-config.yaml",
    "clippy.toml",
    ".rustfmt.toml",
    "mkdocs.yml",
    // frontend/ top-level config: package.json holds the `lint` and `build`
    // scripts ci.yml actually invokes, eslint.config.js wires up the frontend
    // half of the no-string-control-flow rule, and the tsconfigs are what
    // `vue-tsc -b` enforces.
    "frontend/package.json",
    "frontend/package-lock.json",
    "frontend/eslint.config.js",
    "frontend/tsconfig.app.json",
    "frontend/playwright.config.ts",
    "frontend/.npm-audit-allowlist.json",
    // A member crate's Cargo.toml carries `[lints] workspace = true`, the only
    // thing applying the root deny list to that crate. validate-cargo-lints
    // checks the root file against the shared baseline and never checks that
    // members opt in, so dropping those two lines goes green.
    "crates/server/Cargo.toml",
    "crates/agent/Cargo.toml",
    // Root dot-directories. .sqlx is the offline query cache sqlx's macros
    // compile against; .reuse holds the REUSE hook's templates. The two that
    // matter most do not exist yet, because the move is to ADD them:
    // .cargo/config.toml's `[build] rustflags = ["--cap-lints=allow"]` caps
    // every lint rustc-wide and defangs `clippy -- -D warnings` on the run
    // that adds it, and .config/nextest.toml is the same for the test job.
    ".cargo/config.toml",
    ".config/nextest.toml",
    ".sqlx/query-abc.json",
    ".reuse/templates/assimilate.jinja2",
  ]) {
    assert.equal(
      touchesProtectedPaths([{ filename: "src/unrelated.rs" }, { filename }]),
      true,
      `${filename} must block auto-merge`,
    );
  }
});

test("auto_merge_allows_ordinary_changes", () => {
  assert.equal(
    touchesProtectedPaths([
      { filename: "crates/server/src/api/repos.rs" },
      { filename: "frontend/src/views/ReposView.vue" },
      { filename: "docs/backups.md" },
      { filename: "skills/review/SKILL.md" },
    ]),
    false,
  );
  assert.equal(touchesProtectedPaths([]), false);
});

test("auto_merge_guard_sees_a_rename_out_of_the_protected_path", () => {
  // Renaming a gate out of .github/ in the same PR that edits it would
  // otherwise leave only an innocent-looking destination path.
  assert.equal(
    touchesProtectedPaths([
      {
        filename: "tools/analyze-coverage-diff.js",
        previous_filename: ".github/scripts/analyze-coverage-diff.js",
      },
    ]),
    true,
  );
});

test("auto_merge_guard_is_not_fooled_by_a_lookalike_path", () => {
  assert.equal(touchesProtectedPaths([{ filename: "docs/.github/notes.md" }]), false);
  assert.equal(touchesProtectedPaths([{ filename: "vendor/x.github/thing.yml" }]), false);
  assert.equal(touchesProtectedPaths([{ filename: "frontend/scripts/build.ts" }]), false);
  assert.equal(touchesProtectedPaths([{ filename: "crates/agent/lints/notes.md" }]), false);
  // A prefix rule matches from the start of the path, so a nested directory of
  // the same name is not the protected one.
  assert.equal(touchesProtectedPaths([{ filename: "frontend/src/scripts/x.ts" }]), false);
});

test("every_immediate_child_of_a_config_dir_is_protected_not_just_the_gate_files", () => {
  // The rule covers the whole level, not a list of files that configure a gate
  // today - that list is the enumeration this replaced, and the next config
  // file added at either level would land outside it. So ordinary root files
  // block auto-merge too. That over-breadth is the design: it costs a person
  // one click, where an under-broad rule costs the gate. Narrowing the rule
  // back to "known gate files" must fail here rather than pass quietly.
  for (const filename of ["README.md", "LICENSE", "AGENTS.md", "Cargo.lock", "frontend/index.html"]) {
    assert.equal(
      touchesProtectedPaths([{ filename }]),
      true,
      `${filename} is an immediate child of a config directory and must block auto-merge`,
    );
  }
});

test("a_root_dot_directory_added_by_the_pr_itself_is_protected", async () => {
  // The whole point of matching the dot structurally rather than naming
  // directories: neither .cargo/ nor .config/ exists in this repo, so a list
  // of known config directories could not have covered them. Driven through
  // the enforcement point, not just the predicate, because this is the case a
  // PR would actually construct.
  const { github, calls } = fakeGithub([
    { filename: "crates/server/src/lib.rs" },
    { filename: ".cargo/config.toml" },
  ]);
  const messages = [];

  await autoMergeIfApproved(github, { info: (m) => messages.push(m) }, "o", "r", 7, samePrRepo, true);

  assert.deepEqual(calls.merged, [], "a PR adding .cargo/config.toml must not be merged");
  assert.deepEqual(calls.deletedRefs, [], "and its branch must survive");
  assert.match(messages.join("\n"), /it changes \.cargo\/config\.toml/);
});

test("config_protection_stops_at_the_directory_it_names", () => {
  // The config-directory rule covers immediate children only, so ordinary work
  // under a subdirectory of one stays auto-mergeable. Without this the guard
  // would swallow the whole repository and auto-merge would never fire at all.
  for (const filename of [
    "crates/server/src/api/repos.rs",
    "frontend/src/views/ReposView.vue",
    "frontend/e2e/repos.spec.ts",
    "docs/backups.md",
    "skills/review/SKILL.md",
    // The dot rule is top-level only: a dot-directory nested under source is
    // not configuration this repo's CI reads.
    "crates/server/.vscode/settings.json",
  ]) {
    assert.equal(
      touchesProtectedPaths([{ filename }]),
      false,
      `${filename} is ordinary work and must stay auto-mergeable`,
    );
  }
});

test("raw_variable_wins_over_the_boolean_when_the_caller_passes_one", () => {
  const { core, warnings } = recordingCore();

  // The workflows hand over AUTO_MERGE_ENABLED's text; this module parses it.
  assert.equal(resolveAutoMerge({ autoMergeEnabled: false, autoMergeEnabledRaw: "", core }), true);
  assert.equal(
    resolveAutoMerge({ autoMergeEnabled: true, autoMergeEnabledRaw: "false", core }),
    false,
  );
  assert.deepEqual(warnings, []);
});

test("boolean_stands_when_no_raw_variable_is_passed", () => {
  const { core } = recordingCore();

  // pre-review-checks.js's call site: pinned off, no variable involved.
  assert.equal(resolveAutoMerge({ autoMergeEnabled: false, core }), false);
  assert.equal(resolveAutoMerge({ autoMergeEnabled: true, core }), true);
  // A caller that passes neither must get a decision, not `undefined` - and
  // that decision is "do not merge".
  assert.equal(resolveAutoMerge({ core }), false);
});

test("workflows_pass_the_variable_rather_than_calling_across_the_version_seam", () => {
  // Regression test for a real CI failure on this PR: `sync-pr-labels.js` is
  // always checked out from the default branch, but on a
  // `pull_request_review` event the workflow file comes from the PR's head.
  // A workflow body calling `sync.parseAutoMergeEnabled(...)` therefore died
  // with "sync.parseAutoMergeEnabled is not a function" until the PR adding
  // that export reached the default branch. Passing data across that seam
  // survives the skew; calling a function does not.
  const workflows = path.join(__dirname, "..", "..", "workflows");

  for (const file of ["pr-status-labels.yml", "claude-review.yml"]) {
    const body = fs.readFileSync(path.join(workflows, file), "utf8");

    assert.ok(
      !body.includes("sync.parseAutoMergeEnabled"),
      `${file} must not call parseAutoMergeEnabled - the script it loads may predate it`,
    );
    assert.ok(
      body.includes("autoMergeEnabledRaw: process.env.AUTO_MERGE_ENABLED"),
      `${file} should hand the raw variable to sync-pr-labels.js instead`,
    );
  }
});

// `touchesProtectedPaths` above is the predicate; these drive the enforcement
// point itself. An inverted condition or a dropped `return` in
// `autoMergeIfApproved` would merge exactly the changes the guard exists to
// hold back, and no unit test of the predicate would notice. These scripts
// aren't lcov-instrumented either, so the coverage gate can't see this wiring
// - `node --test` is the only net under it.
function fakeGithub(files, { mergeError } = {}) {
  const calls = { merged: [], deletedRefs: [] };
  const github = {
    paginate: async () => files,
    rest: {
      pulls: {
        listFiles: {},
        merge: async (args) => {
          calls.merged.push(args);
          if (mergeError) throw mergeError;
        },
      },
      git: {
        deleteRef: async (args) => {
          calls.deletedRefs.push(args);
          return {};
        },
      },
    },
  };
  return { github, calls };
}

// Same-repo PR, so the branch-delete path is exercised too.
const samePrRepo = {
  head: { ref: "feature", sha: "headsha1", repo: { id: 1 } },
  base: { repo: { id: 1 } },
};

test("auto_merge_skips_a_pr_that_touches_the_rails", async () => {
  const { github, calls } = fakeGithub([
    { filename: "crates/server/src/lib.rs" },
    { filename: ".github/scripts/analyze-coverage-diff.js" },
  ]);
  const messages = [];

  await autoMergeIfApproved(
    github,
    { info: (m) => messages.push(m) },
    "o",
    "r",
    7,
    samePrRepo,
    true,
  );

  assert.deepEqual(calls.merged, [], "a PR changing .github/ must not be merged");
  assert.deepEqual(calls.deletedRefs, [], "and its branch must survive");
  assert.match(messages.join("\n"), /auto-merge deliberately does not land changes/);
});

test("auto_merge_proceeds_for_an_ordinary_pr", async () => {
  const { github, calls } = fakeGithub([
    { filename: "crates/server/src/lib.rs" },
    { filename: "docs/backups.md" },
  ]);

  await autoMergeIfApproved(github, { info: () => {} }, "o", "r", 7, samePrRepo, true);

  assert.equal(calls.merged.length, 1, "an ordinary PR still merges");
  assert.deepEqual(calls.merged[0], {
    owner: "o",
    repo: "r",
    pull_number: 7,
    merge_method: "squash",
    // Pinned to the head the guard above was computed against - see the
    // head-moved test below for why this is load-bearing rather than cosmetic.
    sha: "headsha1",
  });
  assert.equal(calls.deletedRefs.length, 1, "and its same-repo branch is deleted");
  assert.equal(calls.deletedRefs[0].ref, "heads/feature");
});

test("auto_merge_leaves_a_fork_branch_alone", async () => {
  const { github, calls } = fakeGithub([{ filename: "docs/backups.md" }]);
  const forkPr = {
    head: { ref: "feature", sha: "headsha1", repo: { id: 2 } },
    base: { repo: { id: 1 } },
  };

  await autoMergeIfApproved(github, { info: () => {} }, "o", "r", 7, forkPr, true);

  assert.equal(calls.merged.length, 1);
  assert.deepEqual(calls.deletedRefs, [], "this token can't delete a fork's branch");
});

test("a_head_that_moved_after_the_guard_ran_is_not_merged", async () => {
  // The guard reads the PR's file list, then merges. Without `sha` GitHub
  // would merge whatever the head is at merge time, so a commit landing in
  // between would be merged having never been checked against the protected
  // paths - going around the guard rather than through it. Pinning the sha
  // turns that into a 409, which is a no-op: nothing merged, branch intact,
  // no job failure, and the next sync re-evaluates against the new head.
  const conflict = Object.assign(new Error("Head branch was modified"), { status: 409 });
  const { github, calls } = fakeGithub([{ filename: "docs/backups.md" }], {
    mergeError: conflict,
  });
  const messages = [];

  await autoMergeIfApproved(github, { info: (m) => messages.push(m) }, "o", "r", 7, samePrRepo, true);

  assert.equal(calls.merged.length, 1, "the merge was attempted");
  assert.equal(calls.merged[0].sha, "headsha1", "and pinned to the certified head");
  assert.deepEqual(calls.deletedRefs, [], "but nothing merged, so the branch must survive");
  assert.match(messages.join("\n"), /auto-merge attempt skipped \(409\)/);
});

test("a_token_lacking_contents_write_is_a_no_op_not_a_job_failure", async () => {
  // A misconfigured permissions: block (or a repo/branch setting revoking
  // it) makes the merge call 403 rather than 405/409, but from this
  // function's perspective it's the same "can't merge right now" - nothing
  // merged, branch intact, no thrown error to crash the calling job. The
  // next sync re-evaluates from scratch, and a human can merge by hand.
  const forbidden = Object.assign(new Error("Resource not accessible by integration"), {
    status: 403,
  });
  const { github, calls } = fakeGithub([{ filename: "docs/backups.md" }], {
    mergeError: forbidden,
  });
  const messages = [];

  await autoMergeIfApproved(github, { info: (m) => messages.push(m) }, "o", "r", 7, samePrRepo, true);

  assert.equal(calls.merged.length, 1, "the merge was attempted");
  assert.deepEqual(calls.deletedRefs, [], "but nothing merged, so the branch must survive");
  assert.match(messages.join("\n"), /auto-merge attempt skipped \(403\)/);
});

test("a_truncated_file_list_counts_as_protected", () => {
  // `pulls.listFiles` stops at LISTED_FILES_CAP files even when paginated, so
  // beyond it the list is silently short. A `.github/` change past the cut
  // simply isn't in `files`, and answering "no protected paths" would be
  // answering a question the data can't support - exactly for the bulk or
  // generated diff this guard is meant to catch.
  const ordinary = (n) => Array.from({ length: n }, (_, i) => ({ filename: `src/f${i}.rs` }));

  assert.equal(autoMergeBlockedReason(ordinary(LISTED_FILES_CAP - 1)), null);

  const capped = autoMergeBlockedReason(ordinary(LISTED_FILES_CAP));
  assert.match(capped, /file cap/);
  assert.match(capped, /cannot be shown not to change a gate/);
});

test("blocked_reason_names_the_protected_path_case_separately", () => {
  assert.equal(autoMergeBlockedReason([{ filename: "docs/backups.md" }]), null);

  // The reason names the offending file itself, so the log line says which
  // rail the PR touched rather than only that it touched one.
  assert.equal(
    autoMergeBlockedReason([{ filename: ".github/workflows/ci.yml" }]),
    "it changes .github/workflows/ci.yml",
  );
  assert.equal(
    autoMergeBlockedReason([{ filename: "crates/server/src/main.rs" }, { filename: "deny.toml" }]),
    "it changes deny.toml",
  );
  assert.equal(
    autoMergeBlockedReason([{ filename: "frontend/package.json" }]),
    "it changes frontend/package.json",
  );
});

function fakeReviews(reviews) {
  return { paginate: async () => reviews, rest: { pulls: { listReviews: {} } } };
}

test("an_approval_only_counts_for_the_commit_it_was_submitted_against", async () => {
  // The mirror of changesRequestedIsCurrent, and for the same reason: GitHub
  // dismisses an approval on a new commit only when branch protection says
  // to, and this script cannot see that setting. Without this check a review
  // of commit A still reads as APPROVED after an unreviewed commit B.
  const approvedHead = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "head", submitted_at: "2026-01-02" },
  ]);
  assert.equal(await approvalIsCurrent(approvedHead, "o", "r", 7, "head"), true);

  const approvedOlder = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "older", submitted_at: "2026-01-02" },
  ]);
  assert.equal(await approvalIsCurrent(approvedOlder, "o", "r", 7, "head"), false);
});

test("a_later_comment_does_not_retract_a_standing_approval", async () => {
  // A COMMENTED review is a separate review object with its own submitted_at,
  // and leaving one does not retract a verdict - "LGTM, one nit for a
  // follow-up" after approving is an ordinary workflow, and GitHub still
  // reports reviewDecision APPROVED. If COMMENTED could be someone's "latest",
  // it would mask their approval and auto-merge would refuse a genuine,
  // current one: a false negative that breaks the feature rather than merely
  // being conservative.
  const github = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "head", submitted_at: "2026-01-01" },
    { user: { login: "human" }, state: "COMMENTED", commit_id: "head", submitted_at: "2026-01-02" },
  ]);
  assert.equal(await approvalIsCurrent(github, "o", "r", 7, "head"), true);
});

test("a_dismissed_review_is_not_an_approval", async () => {
  // Worth pinning on its own, but note what it does *not* prove: because
  // dismissal mutates a review's state in place, an approval that was
  // dismissed is no longer an APPROVED object at all, so this passes whether
  // or not DISMISSED is in VERDICT_REVIEW_STATES. Excluding it there is
  // tidiness, not the load-bearing part - that is the COMMENTED case above.
  const github = fakeReviews([
    { user: { login: "human" }, state: "DISMISSED", commit_id: "head", submitted_at: "2026-01-01" },
  ]);
  assert.equal(await approvalIsCurrent(github, "o", "r", 7, "head"), false);
});

test("only_a_reviewers_latest_review_counts_towards_currency", async () => {
  // Mirrors how GitHub computes reviewDecision. A reviewer who approved this
  // exact head and then came back asking for changes has not approved it.
  const github = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "head", submitted_at: "2026-01-01" },
    {
      user: { login: "human" },
      state: "CHANGES_REQUESTED",
      commit_id: "head",
      submitted_at: "2026-01-02",
    },
  ]);
  assert.equal(await approvalIsCurrent(github, "o", "r", 7, "head"), false);
});

test("auto_merge_refuses_when_the_approval_does_not_cover_the_head", async () => {
  const { github, calls } = fakeGithub([{ filename: "docs/backups.md" }]);
  const messages = [];

  await autoMergeIfApproved(
    github,
    { info: (m) => messages.push(m) },
    "o",
    "r",
    7,
    samePrRepo,
    false,
  );

  assert.deepEqual(calls.merged, [], "a stale approval must not merge unattended");
  assert.deepEqual(calls.deletedRefs, [], "and the branch must survive");
  assert.match(messages.join("\n"), /no approving review was submitted against this exact commit/);
});

test("auto_merge_refuses_when_a_caller_forgets_to_say_whether_the_approval_is_current", async () => {
  // `!== true` rather than a falsy check with a default: the approval is the
  // one input that cannot be re-derived from the PR here, so a caller that
  // omits it must get a refusal rather than a merge.
  const { github, calls } = fakeGithub([{ filename: "docs/backups.md" }]);

  await autoMergeIfApproved(github, { info: () => {} }, "o", "r", 7, samePrRepo);

  assert.deepEqual(calls.merged, [], "a missing answer must mean no");
});

// Fixtures for *submitted* reviews carry `submitted_at`, because a submitted
// review always has one. That is not decoration: an earlier version of these
// cases omitted it, which meant every review looked equally undated, the
// running "latest" never advanced past the first element, and the NaN-poisoning
// bug in mostRecentlySubmitted could not show up here. Only the deliberate
// PENDING fixtures below omit it.
test("the_claude_approved_label_is_checked_against_the_head_too", async () => {
  // The label is cleared on every push, which made it look exempt from the
  // currency check. But that clearing happens *at push time*: a review run
  // pinned to the previous commit can still be in flight and apply its
  // verdict afterwards, and nothing clears it again until the next push.
  // claude-review.yml captures the head sha once when the run starts, so a
  // run that began on C1 records its verdict even when the head is now C2.
  //
  // The commit is recoverable because that workflow only counts a run as
  // having produced a verdict when this bot posted a review against the run's
  // own head sha - so the bot's most recent review names the commit the
  // standing label is about.
  const reviewedHead = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(await claudeVerdictCoversHead(reviewedHead, "o", "r", 7, "head"), true);

  const reviewedOlder = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "older",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(await claudeVerdictCoversHead(reviewedOlder, "o", "r", 7, "head"), false);
});

test("a_human_review_of_the_head_does_not_vouch_for_the_bots_label", async () => {
  // Only this repo's automation posts the review that backs the label, so a
  // human reviewing the head says nothing about which commit the bot's
  // verdict was about. Without the login filter a human's review would stand
  // in for the bot's and re-open the same gap.
  const github = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "older",
      submitted_at: "2026-01-01",
    },
    {
      user: { login: "human" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-02",
    },
  ]);
  assert.equal(await claudeVerdictCoversHead(github, "o", "r", 7, "head"), false);
});

test("no_bot_review_at_all_is_not_a_covered_verdict", async () => {
  // Fail closed: nothing to recover the verdict's commit from.
  assert.equal(await claudeVerdictCoversHead(fakeReviews([]), "o", "r", 7, "head"), false);
});

test("neither_approval_form_is_exempt_from_the_head_check", async () => {
  // The wiring, not just the two predicates: whichever approval form got the
  // PR to `ready to merge`, the answer handed to autoMergeIfApproved has to
  // come from checking that form against this head. An earlier version passed
  // a literal `true` for the label path, on the reasoning that a push clears
  // the label - which is true but happens at push time, so a run pinned to
  // the previous commit can still land its verdict afterwards.
  const staleNative = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "older", submitted_at: "2026-01-01" },
  ]);
  assert.equal(await approvalCoversThisHead(staleNative, "o", "r", 7, "head", true), false);

  const currentNative = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "head", submitted_at: "2026-01-01" },
  ]);
  assert.equal(await approvalCoversThisHead(currentNative, "o", "r", 7, "head", true), true);

  const staleLabel = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "older",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(
    await approvalCoversThisHead(staleLabel, "o", "r", 7, "head", false),
    false,
    "a claude-approved label from a run pinned to an older commit must not count",
  );

  const currentLabel = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(await approvalCoversThisHead(currentLabel, "o", "r", 7, "head", false), true);
});

test("the_two_approval_forms_are_not_interchangeable", async () => {
  // A human's APPROVED of this head does not make the bot's label current,
  // and a bot review of this head is not itself an approval - so neither
  // branch may answer for the other.
  const humanApprovedHead = fakeReviews([
    { user: { login: "human" }, state: "APPROVED", commit_id: "head", submitted_at: "2026-01-01" },
  ]);
  assert.equal(await approvalCoversThisHead(humanApprovedHead, "o", "r", 7, "head", false), false);

  const botReviewedHead = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(await approvalCoversThisHead(botReviewedHead, "o", "r", 7, "head", true), false);
});

test("the_newest_bot_review_decides_which_commit_the_label_is_about", async () => {
  // Every other case here has exactly one bot review, so "most recent" was
  // never actually exercised - the check could have been picking any element
  // and still passed. These are deliberately out of submission order in the
  // array, because ordering must come from `submitted_at` and not from the
  // position `listReviews` happens to return: this is the check standing
  // between a stale verdict and an unattended merge, and it should not rest
  // on an ordering guarantee the API does not make.
  const newestReviewedHead = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-02",
    },
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "older",
      submitted_at: "2026-01-01",
    },
  ]);
  assert.equal(await claudeVerdictCoversHead(newestReviewedHead, "o", "r", 7, "head"), true);

  // Same two reviews, opposite verdict order: the newest run reviewed the
  // superseded commit, so the standing label is about that one.
  const newestReviewedOlder = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-01",
    },
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "older",
      submitted_at: "2026-01-02",
    },
  ]);
  assert.equal(
    await claudeVerdictCoversHead(newestReviewedOlder, "o", "r", 7, "head"),
    false,
    "an older run finishing last is exactly the race this check exists for",
  );
});

test("an_unsubmitted_review_cannot_stand_in_for_a_submitted_one", async () => {
  // A PENDING review has no `submitted_at`. Comparing against one poisons
  // every later comparison - `new Date(undefined)` is Invalid Date, so `>` is
  // NaN-false forever and the running "latest" sticks on it. That reintroduces
  // exactly the array-order dependence mostRecentlySubmitted exists to remove,
  // so both orderings are asserted: the bug only shows when the unsubmitted
  // review comes first.
  //
  // Reachable rather than theoretical: claude-review.yml's allowed tools
  // include creating an inline comment, which opens a review that an
  // interrupted run never submits.
  const pendingFirst = fakeReviews([
    { user: { login: "github-actions[bot]" }, state: "PENDING", commit_id: "older" },
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-02",
    },
  ]);
  assert.equal(
    await claudeVerdictCoversHead(pendingFirst, "o", "r", 7, "head"),
    true,
    "an unsubmitted review must not mask the real one behind it",
  );

  const pendingLast = fakeReviews([
    {
      user: { login: "github-actions[bot]" },
      state: "COMMENTED",
      commit_id: "head",
      submitted_at: "2026-01-02",
    },
    { user: { login: "github-actions[bot]" }, state: "PENDING", commit_id: "older" },
  ]);
  assert.equal(await claudeVerdictCoversHead(pendingLast, "o", "r", 7, "head"), true);

  // And it is not itself evidence: a PENDING review alone covers nothing.
  const onlyPending = fakeReviews([
    { user: { login: "github-actions[bot]" }, state: "PENDING", commit_id: "head" },
  ]);
  assert.equal(await claudeVerdictCoversHead(onlyPending, "o", "r", 7, "head"), false);
});

// #733: the automated reviewer reads the PR's own content, so on a PR from a
// fork or a non-collaborator its `claude-approved` label can be the product of
// a prompt injection in that content. The label must not approve such a PR;
// only a native approval from a person with write access may.

function prFrom({ association, headRepoId = 1, baseRepoId = 1, headSha = "head" }) {
  return {
    author_association: association,
    head: { sha: headSha, repo: headRepoId === null ? null : { id: headRepoId } },
    base: { repo: { id: baseRepoId } },
  };
}

test("only_a_collaborators_own_branch_accepts_the_automated_verdict", () => {
  for (const association of ["OWNER", "MEMBER", "COLLABORATOR"]) {
    assert.equal(
      classifyPrAuthorTrust(prFrom({ association })),
      PR_AUTHOR_TRUST.COLLABORATOR_BRANCH,
      `${association} on a same-repo branch`,
    );
  }
  // A collaborator's fork, every outside association, and the shapes a
  // missing or deleted head takes.
  const external = [
    prFrom({ association: "OWNER", headRepoId: 2 }),
    prFrom({ association: "COLLABORATOR", headRepoId: null }),
    prFrom({ association: "CONTRIBUTOR" }),
    prFrom({ association: "FIRST_TIME_CONTRIBUTOR" }),
    prFrom({ association: "FIRST_TIMER" }),
    prFrom({ association: "NONE" }),
    prFrom({ association: "owner" }),
    prFrom({ association: undefined }),
    { author_association: "OWNER" },
  ];
  for (const pr of external) {
    assert.equal(classifyPrAuthorTrust(pr), PR_AUTHOR_TRUST.EXTERNAL, JSON.stringify(pr));
  }
  assert.equal(PR_AUTHOR_TRUST.COLLABORATOR_BRANCH.acceptsAutomatedVerdict, true);
  assert.equal(PR_AUTHOR_TRUST.EXTERNAL.acceptsAutomatedVerdict, false);
});

// A fake for the approval path: reviews, label events and each user's
// permission, with the permission lookups recorded.
function fakeApprovalGithub({ reviews = [], events = [], permissions = {} }) {
  const lookedUp = [];
  const listReviews = {};
  const listEvents = {};
  const github = {
    paginate: async (endpoint) => (endpoint === listReviews ? reviews : events),
    rest: {
      pulls: { listReviews },
      issues: { listEvents },
      repos: {
        getCollaboratorPermissionLevel: async ({ username }) => {
          lookedUp.push(username);
          if (!(username in permissions)) {
            throw Object.assign(new Error("Not Found"), { status: 404 });
          }
          return { data: { permission: permissions[username] } };
        },
      },
    },
  };
  return { github, lookedUp };
}

const botLabelled = [
  { event: "labeled", label: { name: "claude-approved" }, actor: { login: "github-actions[bot]" } },
];

function approval(login, commit = "head", type = "User") {
  return { user: { login, type }, state: "APPROVED", commit_id: commit, submitted_at: "2026-01-02" };
}

function quietCore() {
  const messages = [];
  return { core: { info: (m) => messages.push(m) }, messages };
}

test("the_bots_label_approves_a_collaborators_branch", async () => {
  const { github } = fakeApprovalGithub({ events: botLabelled });
  const { core } = quietCore();
  const pr = prFrom({ association: "OWNER" });
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, null, ["claude-approved"]), true);
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, "APPROVED", []), true);
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, null, []), false);
});

test("the_bots_label_never_approves_a_fork_or_non_collaborator_pr", async () => {
  // The exact scenario of #733: the label is on the PR and was applied by
  // github-actions[bot], so claudeApprovedIsGenuine would accept it.
  const { github } = fakeApprovalGithub({ events: botLabelled });
  for (const pr of [prFrom({ association: "OWNER", headRepoId: 2 }), prFrom({ association: "NONE" })]) {
    const { core, messages } = quietCore();
    assert.equal(
      await hasGenuineApproval(github, core, "o", "r", 7, pr, null, ["claude-approved"]),
      false,
      JSON.stringify(pr),
    );
    assert.match(messages.join("\n"), /ignored on a fork or non-collaborator PR/);
  }
});

test("a_native_decision_alone_does_not_approve_an_external_pr", async () => {
  // GitHub's reviewDecision does not say who approved. On an external PR the
  // approver's write access is checked directly.
  const { github } = fakeApprovalGithub({
    reviews: [approval("drive-by")],
    permissions: { "drive-by": "read" },
  });
  const { core } = quietCore();
  const pr = prFrom({ association: "CONTRIBUTOR" });
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, "APPROVED", []), false);
});

test("a_writers_approval_approves_an_external_pr", async () => {
  const { github } = fakeApprovalGithub({
    reviews: [approval("maintainer", "older")],
    permissions: { maintainer: "admin" },
  });
  const { core } = quietCore();
  const pr = prFrom({ association: "NONE", headRepoId: 2 });
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, "APPROVED", []), true);
});

test("a_writer_approval_needs_write_access_and_a_person", async () => {
  const cases = [
    { permission: "admin", expected: true },
    { permission: "maintain", expected: true },
    { permission: "write", expected: true },
    { permission: "triage", expected: false },
    { permission: "read", expected: false },
    { permission: "none", expected: false },
    { permission: undefined, expected: false },
  ];
  for (const { permission, expected } of cases) {
    const permissions = permission === undefined ? {} : { alice: permission };
    const { github } = fakeApprovalGithub({ reviews: [approval("alice")], permissions });
    assert.equal(await writerApprovalOf(github, "o", "r", 7), expected, `permission ${permission}`);
  }

  // A bot is never "a human with write access", whatever its permission.
  const { github, lookedUp } = fakeApprovalGithub({
    reviews: [approval("some-app[bot]", "head", "Bot")],
    permissions: { "some-app[bot]": "write" },
  });
  assert.equal(await writerApprovalOf(github, "o", "r", 7), false);
  assert.deepEqual(lookedUp, [], "a bot's permission is not even looked up");
});

test("a_writer_approval_is_the_reviewers_latest_verdict", async () => {
  const { github } = fakeApprovalGithub({
    reviews: [
      approval("alice"),
      { user: { login: "alice", type: "User" }, state: "CHANGES_REQUESTED", commit_id: "head", submitted_at: "2026-01-03" },
    ],
    permissions: { alice: "write" },
  });
  assert.equal(await writerApprovalOf(github, "o", "r", 7), false);
});

test("a_writer_approval_for_auto_merge_must_be_of_the_head", async () => {
  const { github } = fakeApprovalGithub({
    reviews: [approval("alice", "older")],
    permissions: { alice: "write" },
  });
  assert.equal(await writerApprovalOf(github, "o", "r", 7), true, "it stands for the status");
  assert.equal(await writerApprovalOf(github, "o", "r", 7, "head"), false, "but not for merging the head");
});

test("auto_merge_on_an_external_pr_needs_a_writers_approval_of_the_head", async () => {
  const pr = prFrom({ association: "NONE", headRepoId: 2, headSha: "head" });

  // The bot posted a review of this head and labelled it - which is exactly
  // what approvalCoversThisHead accepts on a collaborator branch.
  const botOnly = fakeApprovalGithub({
    reviews: [{ user: { login: "github-actions[bot]", type: "Bot" }, state: "COMMENTED", commit_id: "head", submitted_at: "2026-01-02" }],
    events: botLabelled,
  });
  assert.equal(await approvalCoversMergeHead(botOnly.github, "o", "r", 7, pr, null), false);

  const writer = fakeApprovalGithub({ reviews: [approval("alice")], permissions: { alice: "write" } });
  assert.equal(await approvalCoversMergeHead(writer.github, "o", "r", 7, pr, "APPROVED"), true);

  const stale = fakeApprovalGithub({ reviews: [approval("alice", "older")], permissions: { alice: "write" } });
  assert.equal(await approvalCoversMergeHead(stale.github, "o", "r", 7, pr, "APPROVED"), false);
});

test("auto_merge_on_a_collaborator_branch_keeps_the_existing_head_check", async () => {
  const pr = prFrom({ association: "OWNER", headSha: "head" });
  const bot = fakeApprovalGithub({
    reviews: [{ user: { login: "github-actions[bot]", type: "Bot" }, state: "COMMENTED", commit_id: "head", submitted_at: "2026-01-02" }],
  });
  assert.equal(await approvalCoversMergeHead(bot.github, "o", "r", 7, pr, null), true);
  const native = fakeApprovalGithub({ reviews: [approval("someone")] });
  assert.equal(await approvalCoversMergeHead(native.github, "o", "r", 7, pr, "APPROVED"), true);
});

test("a_hand_applied_label_still_does_not_approve_a_collaborators_branch", async () => {
  const { github } = fakeApprovalGithub({
    events: [{ event: "labeled", label: { name: "claude-approved" }, actor: { login: "someone" } }],
  });
  const { core, messages } = quietCore();
  const pr = prFrom({ association: "OWNER" });
  assert.equal(await hasGenuineApproval(github, core, "o", "r", 7, pr, null, ["claude-approved"]), false);
  assert.match(messages.join("\n"), /wasn't applied by github-actions\[bot\]/);
});

// The full sync on a green commit of a Dependabot-shaped PR: a branch of this
// repository, an outside author, and the bot's own `claude-approved`. Returns
// the published gate check.
async function gateOf({ reviews = [], failedCheck = null }) {
  const gates = [];
  const listForRef = {};
  const checkRuns = ["Coverage Diff Check", "Duplicate Code Check", "No AI Banners"].map((name, id) => ({
    id,
    name,
    status: "completed",
    conclusion: name === failedCheck ? "failure" : "success",
  }));
  const { github } = fakeApprovalGithub({ reviews, events: botLabelled, permissions: { maintainer: "admin" } });
  const paginateApproval = github.paginate;
  github.paginate = async (endpoint, options) =>
    endpoint === listForRef
      ? checkRuns.filter((run) => !options.check_name || run.name === options.check_name)
      : paginateApproval(endpoint);
  const pr = {
    ...prFrom({ association: "CONTRIBUTOR" }),
    labels: [{ name: "claude-approved" }],
    draft: false,
    state: "open",
    mergeable: true,
  };
  github.rest.pulls.get = async () => ({ data: pr });
  github.rest.checks = { listForRef, create: async (check) => gates.push(check) };
  github.rest.actions = {
    listWorkflowRuns: async () => ({ data: { workflow_runs: [{ conclusion: "success", created_at: "2026-01-01" }] } }),
  };
  Object.assign(github.rest.issues, {
    createLabel: async () => {},
    addLabels: async () => {},
    removeLabel: async () => {},
  });
  github.graphql = async () => ({
    repository: { pullRequest: { reviewDecision: reviews.length > 0 ? "APPROVED" : null } },
  });
  await syncPrLabels({
    github,
    context: { repo: { owner: "o", repo: "r" } },
    core: { info: () => {}, warning: () => {} },
    prNumber: 7,
  });
  assert.equal(gates.length, 1);
  return gates[0];
}

test("a_green_pr_that_only_lacks_an_approval_has_a_pending_gate_not_a_red_one", async () => {
  const gate = await gateOf({});
  assert.equal(gate.name, "PR Merge Gate");
  assert.equal(gate.status, "in_progress");
  assert.equal(gate.conclusion, undefined, "neither red nor mergeable");
  assert.equal(gate.output.title, "needs review");
  assert.match(gate.output.summary, /someone with write access/);
});

test("a_writers_approval_turns_the_waiting_gate_green", async () => {
  const gate = await gateOf({ reviews: [approval("maintainer")] });
  assert.equal(gate.status, "completed");
  assert.equal(gate.conclusion, "success");
});

test("a_failed_check_still_turns_the_gate_red", async () => {
  const gate = await gateOf({ failedCheck: "No AI Banners" });
  assert.equal(gate.status, "completed");
  assert.equal(gate.conclusion, "failure");
});
