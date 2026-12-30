// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { main, pinnedTag, LABEL } = require("../borg-windows-release");

const BUNDLE = join(__dirname, "..", "..", "..", "desktop", "bundle.toml");
const PINNED = pinnedTag(readFileSync(BUNDLE, "utf-8"));
const SHA = "a".repeat(64);

/** A repository whose issues live across runs of the script. */
function repository() {
  const issues = [];
  const comments = [];
  const check = async (tag, digest = `sha256:${SHA}`) => {
    const github = {
      paginate: async () => issues.map((issue) => ({ ...issue })),
      rest: {
        repos: {
          getLatestRelease: async ({ owner, repo }) => {
            assert.equal(`${owner}/${repo}`, "marcpope/borg-windows");
            return { data: { tag_name: tag, assets: [{ name: "borg-windows.zip", digest }] } };
          },
        },
        issues: {
          listForRepo: () => {},
          createLabel: async () => {},
          create: async ({ title, body, labels }) => {
            issues.push({ number: issues.length + 1, state: "open", title, body, labels });
          },
          update: async ({ issue_number: number, owner: _owner, repo: _repo, ...change }) => {
            Object.assign(issues.find((issue) => issue.number === number), change);
          },
          createComment: async ({ issue_number: number, body }) => comments.push([number, body]),
        },
      },
    };
    const context = { repo: { owner: "o", repo: "r" } };
    await main({ github, context, core: { info: () => {} }, bundlePath: BUNDLE });
  };
  return { issues, comments, check };
}

test("the pinned release being the latest opens nothing", async () => {
  const r = repository();
  await r.check(PINNED);
  assert.deepEqual(r.issues, []);
});

test("a new release opens one issue with its digest and what changed", async () => {
  const r = repository();
  await r.check("v9.0.0-win1");
  await r.check("v9.0.0-win1");
  assert.equal(r.issues.length, 1);
  const [issue] = r.issues;
  assert.equal(issue.title, "Update borg-windows to v9.0.0-win1");
  assert.deepEqual(issue.labels, [LABEL.name, "dependencies"]);
  assert.ok(issue.body.includes(`/compare/${PINNED}...v9.0.0-win1`));
  assert.ok(issue.body.includes(SHA));
});

test("a release without a digest says to compute it", async () => {
  const r = repository();
  await r.check("v9.0.0-win1", null);
  assert.match(r.issues[0].body, /lists no SHA-256/);
});

test("a still newer release moves the open issue on", async () => {
  const r = repository();
  await r.check("v9.0.0-win1");
  await r.check("v9.0.1-win1");
  assert.equal(r.issues.length, 1);
  assert.equal(r.issues[0].title, "Update borg-windows to v9.0.1-win1");
});

test("a release whose issue was closed is not reported again, a newer one is", async () => {
  const r = repository();
  await r.check("v9.0.0-win1");
  r.issues[0].state = "closed";
  await r.check("v9.0.0-win1");
  assert.equal(r.issues.length, 1);
  assert.equal(r.issues[0].state, "closed");
  await r.check("v9.0.1-win1");
  assert.equal(r.issues.length, 2);
});

test("the issue is closed once the pin is the latest release", async () => {
  const r = repository();
  await r.check("v9.0.0-win1");
  await r.check(PINNED);
  assert.equal(r.issues[0].state, "closed");
  assert.match(r.comments[0][1], /^Closing: /);
});

test("issues someone else filed under the label are left alone", async () => {
  const r = repository();
  r.issues.push({ number: 1, state: "open", title: "Mine", body: null });
  await r.check(PINNED);
  assert.equal(r.issues[0].state, "open");
  await r.check("v9.0.0-win1");
  assert.equal(r.issues[0].title, "Mine");
  assert.equal(r.issues.length, 2);
});

test("a tag that is not one, or a bundle without the pin, fails the check", async () => {
  const r = repository();
  await assert.rejects(r.check("v1](https://example.test) @someone"), /unexpected tag/);
  assert.deepEqual(r.issues, []);
  assert.throws(() => pinnedTag(""), /pins no borg-windows release/);
});
