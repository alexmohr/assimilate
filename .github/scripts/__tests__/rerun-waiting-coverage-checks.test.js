// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { main, runName, WAITING_STEP } = require("../rerun-waiting-coverage-checks");

const read = (name) => readFileSync(join(__dirname, "..", "..", "workflows", name), "utf-8");

/** Lists `pulls`, or the jobs of a run whose step for waiting ended with `waiting`. */
function paginated(pulls, waiting) {
  const jobs = [{ steps: [{ name: "Set up job", conclusion: "success" }, { name: WAITING_STEP, conclusion: waiting }] }];
  return async (_method, params) => (params.run_id ? jobs : pulls);
}

/**
 * Runs `main` for one open pull request with the CI run 7. `checks` are the
 * runs of coverage-diff-check.yml, `waiting` is how their step for waiting ended.
 */
async function repeated({ checks, waiting = "success" }) {
  const calls = [];
  await main({
    github: {
      paginate: paginated([{ number: 5, head: { sha: "head" } }], waiting),
      rest: {
        pulls: { list: () => {} },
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

test("a check that did not wait is left alone, whether it was published or failed", async () => {
  assert.deepEqual(await repeated({ checks: [waited], waiting: "skipped" }), []);
});

test("one that is still running, or never ran, is left alone", async () => {
  assert.deepEqual(await repeated({ checks: [{ ...waited, status: "queued" }] }), []);
  assert.deepEqual(await repeated({ checks: [other] }), []);
});

test("the newest of several checks of one CI run is repeated", async () => {
  assert.deepEqual(await repeated({ checks: [waited, { ...waited, id: 71 }] }), [71]);
});

test("a pull request whose check can't be repeated does not stop the others", async () => {
  const calls = [];
  const warnings = [];
  const runs = (id) => ({ data: { workflow_runs: [{ id }] } });
  await main({
    github: {
      paginate: paginated([1, 2, 3].map((number) => ({ number, head: { sha: `${number}` } })), "success"),
      rest: {
        pulls: { list: () => {} },
        actions: {
          listWorkflowRuns: async ({ workflow_id: workflow, head_sha: sha }) =>
            workflow === "ci.yml"
              ? runs(Number(sha))
              : {
                  data: {
                    workflow_runs: [1, 2, 3].map((id) => ({
                      id: id * 10,
                      display_title: runName(id),
                      status: "completed",
                    })),
                  },
                },
          reRunWorkflow: async ({ run_id: id }) => {
            if (id === 20) throw new Error("already running");
            calls.push(id);
          },
        },
      },
    },
    context: { repo: { owner: "o", repo: "r" }, payload: { repository: { default_branch: "main" } } },
    core: { info: () => {}, warning: (message) => warnings.push(message) },
  });
  assert.deepEqual(calls, [10, 30]);
  assert.deepEqual(warnings, ["The coverage check of #2 was not repeated: already running"]);
});

test("the workflow's run has the name it is looked up by", () => {
  const name = read("coverage-diff-check.yml").match(/^run-name: (.*)$/m)[1];
  assert.equal(name, runName("${{ github.event.workflow_run.id }}"));
});

test("the step that marks a run as waiting runs only when it waits", () => {
  const step = read("coverage-diff-check.yml").split(`- name: ${WAITING_STEP}\n`)[1];
  assert.match(step, /^ +if: steps\.baseline\.outputs\.waiting == 'true'\n/);
});

test("the checks are repeated before the run that has the coverage is cancelled", () => {
  const ci = read("ci.yml");
  const repeat = ci.indexOf("uses: ./.github/actions/rerun-waiting-coverage-checks");
  assert.ok(repeat > 0 && repeat < ci.indexOf("uses: ./.github/actions/cancel-superseded-main-runs"));
  assert.match(read("coverage-diff-check.yml"), /if: github\.event\.workflow_run\.event == 'push'/);
});
