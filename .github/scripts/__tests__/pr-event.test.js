// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const assert = require("node:assert/strict");
const { test } = require("node:test");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const { parseEvent, resolvePrEvent, PR_EVENT_ACTIONS } = require("../lib/pr-event.js");

const WORKFLOWS = path.join(__dirname, "..", "..", "workflows");
const HEAD = "a".repeat(40);

function core() {
  const log = { info: [], warning: [] };
  return { log, info: (m) => log.info.push(m), warning: (m) => log.warning.push(m) };
}

function context({ event = "pull_request", conclusion = "success", headSha = HEAD } = {}) {
  return {
    repo: { owner: "alexmohr", repo: "assimilate" },
    payload: { workflow_run: { id: 7, event, conclusion, head_sha: headSha } },
  };
}

function prResponse(overrides = {}) {
  return {
    number: 12,
    state: "open",
    draft: false,
    labels: [{ name: "needs review" }],
    head: { sha: HEAD, repo: { full_name: "someone/assimilate" } },
    base: { repo: { full_name: "alexmohr/assimilate" } },
    ...overrides,
  };
}

function github(pr, calls = []) {
  return {
    rest: {
      pulls: {
        get: async (args) => {
          calls.push(args);
          return { data: pr };
        },
      },
    },
  };
}

function eventFile(obj) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pr-event-"));
  const file = path.join(dir, "event.json");
  fs.writeFileSync(file, typeof obj === "string" ? obj : JSON.stringify(obj));
  return file;
}

test("a well-formed event parses, with the label kept only for label actions", () => {
  assert.deepEqual(parseEvent('{"number":12,"action":"synchronize","label":"x"}'), {
    number: 12,
    action: "synchronize",
    label: null,
  });
  assert.deepEqual(parseEvent('{"number":3,"action":"labeled","label":"needs review"}'), {
    number: 3,
    action: "labeled",
    label: "needs review",
  });
});

test("malformed events are rejected", () => {
  const bad = [
    "not json",
    "[]",
    "null",
    '{"number":0,"action":"opened"}',
    '{"number":-1,"action":"opened"}',
    '{"number":1.5,"action":"opened"}',
    '{"number":"12","action":"opened"}',
    '{"number":12,"action":"closed"}',
    '{"number":12}',
    '{"number":12,"action":"labeled"}',
    '{"number":12,"action":"unlabeled","label":""}',
    JSON.stringify({ number: 12, action: "labeled", label: "x".repeat(101) }),
    JSON.stringify({ number: 12, action: "opened", pad: "x".repeat(5000) }),
  ];
  for (const text of bad) assert.throws(() => parseEvent(text), undefined, text.slice(0, 40));
});

test("every action pr-event.yml subscribes to is accepted, and no other", () => {
  const yml = fs.readFileSync(path.join(WORKFLOWS, "pr-event.yml"), "utf-8");
  const types = yml.match(/types:\s*\[([^\]]*)\]/)[1].split(",").map((t) => t.trim());
  assert.deepEqual(types.sort(), Object.values(PR_EVENT_ACTIONS).sort());
});

test("a verified event returns the live PR", async () => {
  const calls = [];
  const r = await resolvePrEvent({
    github: github(prResponse(), calls),
    context: context(),
    core: core(),
    eventPath: eventFile({ number: 12, action: "synchronize", label: null }),
  });
  assert.equal(r.number, 12);
  assert.equal(r.action, "synchronize");
  assert.equal(r.pr.head.repo.full_name, "someone/assimilate");
  assert.deepEqual(calls, [{ owner: "alexmohr", repo: "assimilate", pull_number: 12 }]);
});

test("an artifact naming a PR at another commit is ignored", async () => {
  const c = core();
  const r = await resolvePrEvent({
    github: github(prResponse({ head: { sha: "b".repeat(40), repo: { full_name: "x/y" } } })),
    context: context(),
    core: c,
    eventPath: eventFile({ number: 12, action: "synchronize" }),
  });
  assert.equal(r, null);
  assert.match(c.log.info.join("\n"), /skipping/);
});

test("a PR targeting another repository is an error", async () => {
  await assert.rejects(
    resolvePrEvent({
      github: github(prResponse({ base: { repo: { full_name: "other/repo" } } })),
      context: context(),
      core: core(),
      eventPath: eventFile({ number: 12, action: "opened" }),
    }),
    /does not target/,
  );
});

test("closed PRs, failed runs, other events and a missing artifact do nothing", async () => {
  const file = eventFile({ number: 12, action: "opened" });
  const cases = [
    { gh: github(prResponse({ state: "closed" })), ctx: context(), file },
    { gh: github(prResponse()), ctx: context({ conclusion: "failure" }), file },
    { gh: github(prResponse()), ctx: context({ event: "push" }), file },
    { gh: github(prResponse()), ctx: context(), file: path.join(os.tmpdir(), "no-such-file.json") },
  ];
  for (const { gh, ctx, file: f } of cases) {
    assert.equal(await resolvePrEvent({ github: gh, context: ctx, core: core(), eventPath: f }), null);
  }
});

test("labelPresent comes from the live labels, never from the artifact", async () => {
  const run = (labels, label) =>
    resolvePrEvent({
      github: github(prResponse({ labels })),
      context: context(),
      core: core(),
      eventPath: eventFile({ number: 12, action: "labeled", label }),
    });
  assert.equal((await run([{ name: "needs review" }], "needs review")).labelPresent, true);
  assert.equal((await run([], "needs review")).labelPresent, false);
  assert.equal((await run([{ name: "other" }], "needs review")).labelPresent, false);
});

test("no workflow uses pull_request_target any more", () => {
  for (const file of fs.readdirSync(WORKFLOWS).filter((f) => /\.ya?ml$/.test(f))) {
    const code = fs
      .readFileSync(path.join(WORKFLOWS, file), "utf-8")
      .split("\n")
      .filter((l) => !l.trim().startsWith("#"))
      .join("\n");
    assert.doesNotMatch(code, /^\s*pull_request_target:/m, file);
  }
});

test("pr-event.yml holds no token permissions", () => {
  const yml = fs.readFileSync(path.join(WORKFLOWS, "pr-event.yml"), "utf-8");
  assert.match(yml, /^permissions:\s*\{\}\s*$/m);
  assert.match(yml, /^\s+pull_request:\s*$/m);
});

test("every consumer chains off PR Event and verifies its artifact", () => {
  for (const file of ["duplicate-code-check.yml", "pr-status-labels.yml", "claude-review.yml"]) {
    const yml = fs.readFileSync(path.join(WORKFLOWS, file), "utf-8");
    assert.match(yml, /workflow_run:\s*\n\s*workflows:\s*\[[^\]]*"PR Event"[^\]]*\]/, file);
    assert.match(yml, /run-id:\s*\$\{\{\s*github\.event\.workflow_run\.id\s*\}\}/, file);
    assert.match(yml, /resolvePrEvent\(/, file);
  }
});

test("the merge gate re-evaluates when No AI Check finishes", () => {
  // No AI Check is the one required check a PR description edit re-runs. If
  // the gate is computed while it runs, only its completion can move the gate
  // off "waiting on: No AI Banners".
  const yml = fs.readFileSync(path.join(WORKFLOWS, "pr-status-labels.yml"), "utf-8");
  assert.match(yml, /workflow_run:\s*\n\s*workflows:\s*\[[^\]]*"No AI Check"[^\]]*\]/);
  const noAi = fs.readFileSync(path.join(WORKFLOWS, "no-ai-check.yml"), "utf-8");
  assert.match(noAi, /^name: No AI Check$/m);
});

test("the event is read from the workspace by default", async () => {
  const workspace = fs.mkdtempSync(path.join(os.tmpdir(), "pr-event-workspace-"));
  fs.mkdirSync(path.join(workspace, "pr-event"));
  fs.writeFileSync(
    path.join(workspace, "pr-event", "event.json"),
    '{"number":12,"action":"synchronize"}',
  );
  const previous = process.env.GITHUB_WORKSPACE;
  process.env.GITHUB_WORKSPACE = workspace;
  try {
    const event = await resolvePrEvent({
      github: github(prResponse()),
      context: context(),
      core: core(),
    });
    assert.equal(event.number, 12);
  } finally {
    if (previous === undefined) delete process.env.GITHUB_WORKSPACE;
    else process.env.GITHUB_WORKSPACE = previous;
  }
});

test("every workflow that downloads the event checks the download action out", () => {
  // A sparse checkout without it fails the step, which continue-on-error
  // hides: the workflow would then ignore every PR event.
  const action = ".github/actions/download-pr-event";
  const users = fs
    .readdirSync(WORKFLOWS)
    .map((name) => ({ name, yml: fs.readFileSync(path.join(WORKFLOWS, name), "utf-8") }))
    .filter(({ yml }) => yml.includes(`uses: ./${action}`));
  assert.deepEqual(
    users.map(({ name }) => name).sort(),
    ["claude-review.yml", "duplicate-code-check.yml", "pr-status-labels.yml"],
  );
  for (const { name, yml } of users) {
    const checkout = yml.slice(0, yml.indexOf(`uses: ./${action}`));
    assert.match(checkout, /sparse-checkout: \|\n\s+\.github\/actions\/download-pr-event\n/, name);
  }
});
