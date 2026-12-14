// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

/**
 * The server compose file, and every copy of it users paste from the docs and
 * the website, must keep PostgreSQL off the host's network and refuse to start
 * without a password (#756). A published port with a default password let
 * anyone who could reach the host log in to the database.
 */
const ROOT = join(__dirname, "..", "..", "..");

function read(path) {
  return readFileSync(join(ROOT, path), "utf-8");
}

/** The ```yaml blocks of a Markdown file that define compose services. */
function markdownComposeFiles(path) {
  return [...read(path).matchAll(/^```ya?ml\n([\s\S]*?)^```$/gm)]
    .map((m) => m[1])
    .filter((yaml) => /^services:$/m.test(yaml) && yaml.includes("POSTGRES_PASSWORD"));
}

/** The compose file the website's quick start shows, as a user copies it. */
function websiteComposeFile() {
  const match = read("website/index.html").match(/<code id="compose">([\s\S]*?)<\/code>/);
  assert.ok(match, 'website/index.html has no <code id="compose"> block');
  return match[1]
    .replace(/<[^>]+>/g, "")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
}

const COMPOSE_FILES = [
  { source: "docker-compose.yml", yaml: read("docker-compose.yml") },
  ...markdownComposeFiles("docs/getting-started.md").map((yaml) => ({
    source: "docs/getting-started.md",
    yaml,
  })),
  ...markdownComposeFiles("docs/index.md").map((yaml) => ({ source: "docs/index.md", yaml })),
  { source: "website/index.html", yaml: websiteComposeFile() },
];

/** The lines of the service whose image is postgres, without comments. */
function postgresService(yaml) {
  const services = [];
  let current = null;
  for (const line of yaml.split("\n")) {
    if (/^ {2}[\w-]+:\s*$/.test(line)) {
      current = [];
      services.push(current);
    } else if (/^\S/.test(line)) {
      current = null;
    } else if (current && !line.trim().startsWith("#")) {
      current.push(line);
    }
  }
  return services.find((lines) => lines.some((l) => /^\s+image:\s*postgres(:|\s*$)/.test(l)));
}

test("every server compose file the repository ships or shows is checked", () => {
  // Guards the extraction: a renamed heading or code block must not leave
  // the checks below passing over nothing.
  const sources = new Set(COMPOSE_FILES.map((f) => f.source));
  assert.deepEqual(
    [...sources].sort(),
    ["docker-compose.yml", "docs/getting-started.md", "docs/index.md", "website/index.html"],
  );
});

for (const { source, yaml } of COMPOSE_FILES) {
  test(`${source}: PostgreSQL publishes no port`, () => {
    const service = postgresService(yaml);
    assert.ok(service, `${source} has no postgres service`);
    const ports = service.filter((l) => /^\s+ports:/.test(l));
    assert.deepEqual(ports, [], `${source} publishes the PostgreSQL port`);
  });

  test(`${source}: POSTGRES_PASSWORD is mandatory and has no default`, () => {
    const uses = [...yaml.matchAll(/\$\{POSTGRES_PASSWORD([^}]*)\}/g)].map((m) => m[1]);
    assert.ok(uses.length >= 2, `${source} should pass POSTGRES_PASSWORD to postgres and server`);
    for (const modifier of uses) {
      assert.match(modifier, /^:\?\S/, `${source} uses \${POSTGRES_PASSWORD${modifier}}`);
    }
    assert.doesNotMatch(yaml, /^\s+POSTGRES_PASSWORD:\s*[^$\s]/m, `${source} hard-codes a password`);
    assert.doesNotMatch(yaml, /borg_secret/, `${source} still mentions the old default password`);
  });
}
