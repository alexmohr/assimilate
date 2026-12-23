// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");

const {
  syncAdvisoryIssues,
  parseReports,
  REMINDER_INTERVAL_DAYS,
} = require("../advisory-issues");

const ID = "RUSTSEC-2026-0001";
const DAY_MS = 24 * 60 * 60 * 1000;
const SUMMARY = { type: "summary", fields: { advisories: { errors: 1 } } };

const crate = (name, parents = [], version = "1.0.0") => ({ Krate: { name, version }, parents });

function diagnostic(id = ID, { graphs = [crate("bad", [crate("app")])], ...advisory } = {}) {
  return {
    type: "diagnostic",
    fields: {
      code: "vulnerability",
      severity: "error",
      message: "bad is bad",
      notes: ["ID: x", "Solution: Upgrade to >=2.0.0"],
      graphs,
      advisory: {
        id,
        package: "bad",
        title: "Bad | worse",
        description: "Found by @someone.",
        date: "2026-01-01",
        aliases: ["CVE-2026-1"],
        ...advisory,
      },
    },
  };
}

const jsonl = (entries) =>
  ["   Compiling something", ...entries.map((e) => JSON.stringify(e))].join("\n");

/** A GitHub with the given issues; `writes` records every call that changes one. */
async function sync(entries, issues = [], desktop = [SUMMARY]) {
  const state = structuredClone(issues);
  const writes = [];
  const find = (number) => state.find((i) => i.number === number);
  const github = {
    paginate: async (_endpoint, { labels }) => {
      assert.equal(labels, "advisory");
      return structuredClone(state);
    },
    rest: {
      issues: {
        listForRepo: () => {},
        createLabel: async () => {
          throw Object.assign(new Error("exists"), { status: 422 });
        },
        create: async (args) => {
          writes.push(["create", args]);
          const issue = { ...args, number: 100 + state.length, state: "open" };
          state.push(issue);
          return { data: issue };
        },
        update: async (args) => {
          writes.push(["update", args]);
          Object.assign(find(args.issue_number), args);
        },
        createComment: async (args) => writes.push(["comment", args]),
      },
    },
  };
  const log = { failures: [], warnings: [] };
  const dir = mkdtempSync(join(tmpdir(), "advisories-"));
  try {
    const reports = [
      ["Cargo.lock", entries],
      ["desktop/Cargo.lock", desktop],
    ].map(([lockfile, lines], i) => {
      const path = join(dir, `${i}.jsonl`);
      writeFileSync(path, jsonl(lines));
      return { lockfile, path };
    });
    await syncAdvisoryIssues({
      github,
      context: { repo: { owner: "o", repo: "r" }, serverUrl: "https://github.com", runId: 5 },
      core: {
        info: () => {},
        warning: (m) => log.warnings.push(m),
        setFailed: (m) => log.failures.push(m),
      },
      reports,
    });
  } finally {
    rmSync(dir, { recursive: true });
  }
  return { state, writes, kinds: writes.map(([kind]) => kind), ...log };
}

/** The issue a first run files, last touched `idleDays` ago. */
async function filedIssue({ idleDays = 0, ...overrides } = {}) {
  const { state } = await sync([diagnostic(), SUMMARY]);
  const updated_at = new Date(Date.now() - idleDays * DAY_MS).toISOString();
  return { ...state[0], updated_at, ...overrides };
}

test("a new advisory opens one issue, with what is needed to act on it", async () => {
  const desktop = [diagnostic(ID, { graphs: [crate("bad", [crate("gui")], "1.1.0")] }), SUMMARY];
  const { writes, kinds, failures } = await sync([diagnostic(), SUMMARY], [], desktop);
  assert.deepEqual(kinds, ["create"]);
  const [, issue] = writes[0];
  assert.equal(issue.title, `${ID} (bad): Bad | worse`);
  assert.deepEqual(issue.labels, ["advisory", "dependencies"]);
  for (const text of [
    "`1.0.0` in `Cargo.lock`, `1.1.0` in `desktop/Cargo.lock`",
    "bad 1.0.0 <- app 1.0.0",
    "bad 1.1.0 <- gui 1.0.0",
    "| Solution | Upgrade to >=2.0.0 |",
    "CVE-2026-1",
  ]) {
    assert.ok(issue.body.includes(text), `missing: ${text}`);
  }
  assert.deepEqual(failures, [], "the issue is the signal, not a failed run");
});

test("nobody is assigned or mentioned, whatever the advisory text says", async () => {
  const issues = [await filedIssue({ idleDays: REMINDER_INTERVAL_DAYS })];
  for (const known of [[], issues]) {
    const { writes } = await sync([diagnostic(ID, { title: "By @someone" }), SUMMARY], known);
    assert.ok(writes.length > 0);
    for (const [, args] of writes) {
      assert.equal(args.assignees, undefined);
      assert.doesNotMatch(`${args.title} ${args.body}`, /@\w/);
    }
  }
});

test("a known advisory is left alone until the reminder is due", async () => {
  const recent = await sync(
    [diagnostic(), SUMMARY],
    [await filedIssue({ idleDays: REMINDER_INTERVAL_DAYS - 1 })],
  );
  assert.deepEqual(recent.kinds, []);

  const idle = await sync(
    [diagnostic(), SUMMARY],
    [await filedIssue({ idleDays: REMINDER_INTERVAL_DAYS })],
  );
  assert.deepEqual(idle.kinds, ["comment"]);
  assert.match(idle.writes[0][1].body, /^Reminder: .* 7 days\./);
});

test("GitHub's line endings are not a change, a new version is", async () => {
  const issue = await filedIssue();
  const crlf = { ...issue, body: issue.body.replace(/\n/g, "\r\n") };
  assert.deepEqual((await sync([diagnostic(), SUMMARY], [crlf])).kinds, []);

  const bumped = diagnostic(ID, { graphs: [crate("bad", [], "1.0.1")] });
  const { kinds, state } = await sync([bumped, SUMMARY], [issue]);
  assert.deepEqual(kinds, ["update"]);
  assert.match(state[0].body, /`1\.0\.1` in `Cargo\.lock`/);
});

test("an issue closed while the advisory is still reported is reopened", async () => {
  const { kinds, state } = await sync(
    [diagnostic(), SUMMARY],
    [await filedIssue({ state: "closed" })],
  );
  assert.deepEqual(kinds, ["update", "comment"]);
  assert.equal(state[0].state, "open");
});

test("an open issue is preferred over a newer closed one", async () => {
  const open = await filedIssue({ number: 1 });
  const closed = await filedIssue({ number: 2, state: "closed" });
  assert.deepEqual((await sync([diagnostic(), SUMMARY], [closed, open])).kinds, []);
});

test("an advisory that is gone closes its issue, and only issues of its kind", async () => {
  const other = { number: 2, title: "Talk about advisories", state: "open" };
  const pr = { number: 3, title: `${ID} fix`, state: "open", pull_request: {} };
  const { state, kinds } = await sync([SUMMARY], [await filedIssue({ number: 1 }), other, pr]);
  assert.deepEqual(kinds, ["comment", "update"]);
  assert.deepEqual(
    state.map((i) => i.state),
    ["closed", "open", "open"],
  );
});

test("an unfinished report changes nothing and fails the run", async () => {
  const { kinds, failures } = await sync([SUMMARY], [await filedIssue()], []);
  assert.deepEqual(kinds, []);
  assert.match(failures[0], /did not finish for desktop\/Cargo\.lock/);
});

test("an error that is not an advisory fails the run after the issues are synced", async () => {
  const yanked = {
    type: "diagnostic",
    fields: { code: "yanked", severity: "error", message: "detected yanked crate" },
  };
  const { kinds, failures, warnings } = await sync([diagnostic(), yanked, SUMMARY]);
  assert.deepEqual(kinds, ["create"]);
  assert.equal(failures.length, 1);
  assert.deepEqual(warnings, ["Cargo.lock: yanked: detected yanked crate"]);
});

test("an advisory reached through many crates lists a limited number of paths", () => {
  const parents = Array.from({ length: 50 }, (_, i) => crate(`p${i}`));
  const text = jsonl([diagnostic(ID, { graphs: [crate("bad", parents)] })]);
  const { advisories } = parseReports([{ lockfile: "Cargo.lock", text }]);
  assert.equal(advisories.get(ID).paths.size, 10);
});

test("a very long description still leaves a body GitHub accepts", async () => {
  const { writes } = await sync([diagnostic(ID, { description: "x".repeat(70_000) }), SUMMARY]);
  assert.ok(writes[0][1].body.length < 65_536);
  assert.match(writes[0][1].body, /### How to resolve/);
});
