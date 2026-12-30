// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

/**
 * sqlx infers nullability from the plan PostgreSQL picks, which changes with
 * table statistics. A job that compiled against the database its tests write
 * to could therefore fail on unchanged code. These checks keep such jobs on
 * the committed cache, and the cache complete.
 */
const WORKFLOW = readFileSync(
  join(__dirname, "..", "..", "workflows", "ci.yml"),
  "utf-8",
);

/** The jobs of ci.yml by name. */
const JOBS = new Map(
  WORKFLOW.split("\njobs:\n")[1]
    .split(/^(?= {2}[a-z-]+:\n)/m)
    .map((body) => [body.match(/^ {2}([a-z-]+):\n/)?.[1], body]),
);

test("jobs that test against the database compile from the sqlx cache", () => {
  assert.match(WORKFLOW, /\n {4}env: &sqlx_offline\n {6}SQLX_OFFLINE: "true"\n/);
  for (const name of ["db-integration", "nightly-tests", "coverage"]) {
    assert.match(JOBS.get(name), /\n {4}env: [&*]sqlx_offline\n/, name);
  }
});

test("the cache check covers the queries that only tests use", () => {
  assert.match(
    JOBS.get("rust"),
    /run: cargo sqlx prepare --check --workspace -- --all-targets\n/,
  );
});
