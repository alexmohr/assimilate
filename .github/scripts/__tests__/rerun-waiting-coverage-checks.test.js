// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { main, runName } = require("../rerun-waiting-coverage-checks");

const read = (name) => readFileSync(join(__dirname, "..", "..", "workflows", name), "utf-8");

/**
 * Runs `main` for one open pull request with the CI run 7. `checks` are the
 * runs of coverage-diff-check.yml, `published` is whether its check exists.
 */
async function repeated({ checks, published = false }) {
  const calls = [];
  await main({
    github: {
      paginate: async () => [{ number: 5, head: { sha: "head" } }],
      rest: {
        pulls: { list: () => {} },
        checks: { listForRef: async () => ({ data: { total_count: published ? 1 : 0 } }) },
        actions: {
          listWorkflowRuns: async (params) => {
            const ci = params.workflow_id === "ci.yml" && params.head_sha === "head";
            return { data: { workflow_runs: ci ? [{ id: 7 }] : checks } };
          },
          reRunWorkflow: async ({ run_id: id }) => calls.push(id),
        },
      },
    },
    context: { repo: { owner: "o", repo: "r" }, payload: { repository: { default_branch: "main" } } },
    core: { info: () => {} },
  });
  return calls;
}

const waited = { id: 70, display_title: runName(7), status: "completed" };
const other = { id: 80, display_title: runName(8), status: "completed" };

test("a check that waited is repeated", async () => {
  assert.deepEqual(await repeated({ checks: [other, waited] }), [70]);
});

test("a check that was published is left alone", async () => {
  assert.deepEqual(await repeated({ checks: [waited], published: true }), []);
});

test("one that is still running, or never ran, is left alone", async () => {
  assert.deepEqual(await repeated({ checks: [{ ...waited, status: "queued" }] }), []);
  assert.deepEqual(await repeated({ checks: [other] }), []);
});

test("the workflow's run has the name it is looked up by", () => {
  const name = read("coverage-diff-check.yml").match(/^run-name: (.*)$/m)[1];
  assert.equal(name, runName("${{ github.event.workflow_run.id }}"));
});

test("the checks are repeated before the run that has the coverage is cancelled", () => {
  const ci = read("ci.yml");
  const repeat = ci.indexOf("uses: ./.github/actions/rerun-waiting-coverage-checks");
  assert.ok(repeat > 0 && repeat < ci.indexOf("uses: ./.github/actions/cancel-superseded-main-runs"));
  assert.match(read("coverage-diff-check.yml"), /if: github\.event\.workflow_run\.event == 'push'/);
});
