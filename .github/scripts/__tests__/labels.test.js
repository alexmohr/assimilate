// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");

const { ensureLabelExists } = require("../lib/labels");

const LABEL = { name: "n", color: "ffffff", description: "d" };

function githubFailingWith(status) {
  const createLabel = async () => {
    throw Object.assign(new Error("refused"), { status });
  };
  return { rest: { issues: { createLabel } } };
}

test("a missing label is created with its color and description", async () => {
  const created = [];
  const github = { rest: { issues: { createLabel: async (args) => created.push(args) } } };
  await ensureLabelExists(github, "o", "r", LABEL);
  assert.deepEqual(created, [{ owner: "o", repo: "r", ...LABEL }]);
});

test("an existing label is fine, any other failure is not", async () => {
  await ensureLabelExists(githubFailingWith(422), "o", "r", LABEL);
  await assert.rejects(ensureLabelExists(githubFailingWith(403), "o", "r", LABEL), /refused/);
});
