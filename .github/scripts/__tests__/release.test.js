// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { execFileSync, spawnSync } = require("node:child_process");
const { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { dirname, join } = require("node:path");
const {
  escapeMarkdown,
  extractSection,
  groupTitles,
  insertSection,
  parseTitle,
  renderSection,
} = require("../lib/changelog.js");
const {
  VERSION_FILES,
  compareVersions,
  newestRelease,
  parseReleaseVersion,
  readVersions,
  versionOfTag,
  writeVersions,
} = require("../lib/release-version.js");
const { imageTags } = require("../release.js");

const ROOT = join(__dirname, "..", "..", "..");
const RELEASE = join(ROOT, ".github", "scripts", "release.js");
const CHANGELOG = readFileSync(join(ROOT, "CHANGELOG.md"), "utf-8");
const HEADER = "# Changelog\n\nWhat changed.\n";

test("a release tag is v and a version ending in .0", () => {
  assert.equal(versionOfTag("v0.2.0"), "0.2.0");
  assert.equal(versionOfTag("v12.0.0"), "12.0.0");
  for (const tag of [
    "",
    "v",
    "0.2.0",
    "nightly",
    "v0.2",
    "v0.2.0.0",
    "v00.2.0",
    "v0.02.0",
    "v0.2.0-rc.1",
    "v0.2.0+build",
    "v0.2.0 ",
    "v0.2.0\n",
    "v0.2.0;id",
    "v$(id)",
    "vv0.2.0",
    "v9999999.0.0",
    // The builds of main count up from here.
    "v0.2.1",
  ]) {
    assert.throws(() => versionOfTag(tag), Error, JSON.stringify(tag));
  }
  assert.throws(() => parseReleaseVersion("v0.2.0"));
});

test("versions are ordered by number, not by text", () => {
  assert.ok(compareVersions("0.10.0", "0.9.0") > 0);
  assert.ok(compareVersions("1.0.0", "0.99.0") > 0);
  assert.ok(compareVersions("0.2.0", "0.2.7") < 0);
  assert.equal(compareVersions("0.2.0", "0.2.0"), 0);
});

test("the newest release ignores tags that name none", () => {
  assert.equal(newestRelease(["v0.9.0", "v0.10.0", "nightly", "v2", "very-new"]), "0.10.0");
  assert.equal(newestRelease(["nightly"]), null);
});

test("only the latest release moves the shared image tags", () => {
  assert.deepEqual(imageTags("1.4.0", true), [
    "type=raw,value=1.4.0",
    "type=raw,value=1.4",
    "type=raw,value=1",
    "type=raw,value=latest",
  ]);
  assert.deepEqual(imageTags("0.2.0", true), [
    "type=raw,value=0.2.0",
    "type=raw,value=0.2",
    "type=raw,value=latest",
  ]);
  assert.deepEqual(imageTags("0.2.0", false), ["type=raw,value=0.2.0"]);
});

test("a conventional title is split into its parts", () => {
  assert.deepEqual(parseTitle("feat(repo-hosts)!: set the address once"), {
    type: "feat",
    scope: "repo-hosts",
    breaking: true,
    subject: "set the address once",
  });
  assert.deepEqual(parseTitle("fix: stop: now"), {
    type: "fix",
    scope: null,
    breaking: false,
    subject: "stop: now",
  });
  for (const title of ["Fix the thing", "feat:", "feat(a: b", "Merge branch x", ""]) {
    assert.equal(parseTitle(title), null, title);
  }
});

test("a title cannot put links, HTML or mentions into the notes", () => {
  assert.equal(
    escapeMarkdown("[x](https://evil.example) <img src=x> **b** & @someone/team"),
    "\\[x\\](https://evil.example) \\<img src=x\\> \\*\\*b\\*\\* \\& `@someone/team`",
  );
  assert.equal(escapeMarkdown("read `<a> @b` and SECRET_KEY, not _this_"), "read `<a> @b` and SECRET_KEY, not \\_this\\_");
  assert.equal(escapeMarkdown("one ` alone \\ here"), "one \\` alone \\\\ here");
});

const TITLES = [
  "feat(agent): run on macOS",
  "feat(api)!: drop the old route",
  "fix(agent): run on macOS",
  "fix(agent): run on macOS",
  "perf: read less",
  "docs: a page",
  "refactor(api)!: rename a field",
  "fix(ci): a workflow",
  "Fix something",
];

test("a section lists what a user notices, by kind, once", () => {
  const { groups, unsorted } = groupTitles(TITLES, { first: false });
  assert.deepEqual(unsorted, ["Fix something"]);
  assert.equal(
    renderSection({ version: "0.3.0", date: "2027-01-02", groups, first: false }),
    `## 0.3.0 (2027-01-02)

### Breaking changes

- **api:** Drop the old route
- **api:** Rename a field

### Features

- **agent:** Run on macOS

### Fixes

- **agent:** Run on macOS

### Performance

- Read less`,
  );
});

test("the first release lists only features", () => {
  const { groups } = groupTitles(TITLES, { first: true });
  const section = renderSection({ version: "0.2.0", date: "2027-01-01", groups, first: true });
  assert.match(section, /^The first version release\./m);
  assert.deepEqual(section.match(/^(###|-) .*$/gm), [
    "### Features",
    "- **agent:** Run on macOS",
    "- **api:** Drop the old route",
  ]);
});

test("a release without a notable change says so", () => {
  const { groups } = groupTitles(["docs: a page"], { first: false });
  assert.equal(
    renderSection({ version: "0.3.0", date: "2027-01-02", groups, first: false }),
    "## 0.3.0 (2027-01-02)\n\nNo changes that a user would notice.",
  );
});

test("a new section goes above the older ones and is read back alone", () => {
  const one = insertSection(HEADER, "## 0.2.0 (2027-01-01)\n\n- First");
  assert.equal(one, `${HEADER}\n## 0.2.0 (2027-01-01)\n\n- First\n`);
  const two = insertSection(one, "## 0.3.0 (2027-01-02)\n\n### Fixes\n\n- Second");
  assert.equal(
    two,
    `${HEADER}\n## 0.3.0 (2027-01-02)\n\n### Fixes\n\n- Second\n\n## 0.2.0 (2027-01-01)\n\n- First\n`,
  );
  assert.equal(extractSection(two, "0.3.0"), "### Fixes\n\n- Second");
  assert.equal(extractSection(two, "0.2.0"), "- First");
  assert.equal(extractSection(two, "0.2"), null);
  assert.equal(extractSection(HEADER, "0.2.0"), null);
});

test("every file with the version is found, and only the version changes", () => {
  const found = new Set();
  for (const file of VERSION_FILES) {
    const text = readFileSync(join(ROOT, file.path), "utf-8");
    const versions = readVersions(file, text);
    versions.forEach((version) => found.add(version));
    const changed = writeVersions(file, text, "98.76.0");
    assert.deepEqual(new Set(readVersions(file, changed)), new Set(["98.76.0"]), file.path);
    const lines = text.split("\n");
    const differing = changed.split("\n").filter((line, index) => line !== lines[index]);
    assert.equal(differing.length, file.patterns.length, file.path);
  }
  assert.equal(found.size, 1, `the files disagree: ${[...found]}`);
});

test("a lock file entry of another crate with our name is not touched", () => {
  const lock = VERSION_FILES.find((file) => file.path === "Cargo.lock");
  const foreign = 'name = "agent"\nversion = "0.1.0"\nsource = "registry"\n';
  assert.throws(() => readVersions(lock, foreign), /Cargo\.lock: no version found/);
});

/** A repository with the files a release changes, and `main` pushed. */
function repository(t, titles) {
  const dir = mkdtempSync(join(tmpdir(), "release-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const env = {
    PATH: process.env.PATH,
    HOME: dir,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "t",
    GIT_AUTHOR_EMAIL: "t@example.com",
    GIT_COMMITTER_NAME: "t",
    GIT_COMMITTER_EMAIL: "t@example.com",
  };
  const git = (...args) => execFileSync("git", args, { cwd: dir, env, encoding: "utf-8" });
  const commit = (title) => git("commit", "--quiet", "--allow-empty", "-m", title);
  for (const { path } of VERSION_FILES) {
    mkdirSync(dirname(join(dir, path)), { recursive: true });
    writeFileSync(join(dir, path), readFileSync(join(ROOT, path)));
  }
  writeFileSync(join(dir, "CHANGELOG.md"), HEADER);
  git("init", "--quiet", "--initial-branch=main");
  // Start from a fixed version, whatever the real files carry by now.
  for (const file of VERSION_FILES) {
    const path = join(dir, file.path);
    writeFileSync(path, writeVersions(file, readFileSync(path, "utf-8"), "0.1.0"));
  }
  git("add", ".");
  titles.forEach(commit);
  const output = join(dir, ".git", "github-output");
  return {
    commit,
    dir,
    git,
    push: () => git("update-ref", "refs/remotes/origin/main", "HEAD"),
    read: (path) => readFileSync(join(dir, path), "utf-8"),
    release: (...args) =>
      spawnSync(process.execPath, [RELEASE, ...args], {
        cwd: dir,
        env: { ...env, GITHUB_OUTPUT: output },
        encoding: "utf-8",
      }),
    output: () => readFileSync(output, "utf-8"),
  };
}

function passes(result) {
  assert.equal(result.status, 0, result.stderr);
  return result.stdout;
}

function fails(result, message) {
  assert.equal(result.status, 1, result.stdout);
  assert.match(result.stderr, message);
}

test("two releases in a row: prepare, check and notes", (t) => {
  const repo = repository(t, ["feat: one", "fix: two", "Three"]);
  repo.push();
  fails(repo.release("check", "v0.2.0"), /the files of this commit carry version 0\.1\.0/);

  const report = passes(repo.release("prepare", "0.2.0"));
  assert.match(report, /no conventional commit:\n {2}Three\n/);
  assert.match(repo.read("crates/server/Cargo.toml"), /^version = "0\.2\.0"$/m);
  repo.git("commit", "--quiet", "--all", "-m", "chore(release): v0.2.0");
  fails(repo.release("check", "v0.2.0"), /this commit is not on main/);
  repo.push();
  assert.match(passes(repo.release("check", "v0.2.0")), /as the latest version/);
  assert.equal(
    repo.output(),
    "version=0.2.0\nlatest=true\nimage-tags<<END_OF_TAGS\n" +
      "type=raw,value=0.2.0\ntype=raw,value=0.2\ntype=raw,value=latest\nEND_OF_TAGS\n",
  );
  repo.git("tag", "v0.2.0");
  repo.git("tag", "nightly");

  repo.commit("fix(agent): four");
  assert.doesNotMatch(passes(repo.release("prepare", "0.3.0")), /no conventional commit/);
  const notes = passes(repo.release("notes", "0.3.0"));
  assert.equal(notes, "### Fixes\n\n- **agent:** Four\n");
  repo.git("commit", "--quiet", "--all", "-m", "chore(release): v0.3.0");
  repo.push();
  repo.git("tag", "v0.3.0");
  passes(repo.release("check", "v0.3.0"));

  // Publishing 0.2.0 again must leave `latest` with 0.3.0.
  repo.git("checkout", "--quiet", "v0.2.0");
  assert.doesNotMatch(passes(repo.release("check", "v0.2.0")), /latest/);
  assert.match(repo.output(), /latest=false\nimage-tags<<END_OF_TAGS\ntype=raw,value=0\.2\.0\nEND_OF_TAGS\n$/);
});

test("prepare refuses a version that is not newer, and a shallow clone", (t) => {
  const repo = repository(t, ["feat: one", "fix: two"]);
  fails(repo.release("prepare", "0.1.0"), /not newer than 0\.1\.0/);
  fails(repo.release("prepare", "0.0.0"), /not newer than 0\.1\.0/);
  fails(repo.release("prepare", "0.2.1"), /a release ends in \.0/);
  writeFileSync(join(repo.dir, ".git", "shallow"), repo.git("rev-parse", "HEAD"));
  fails(repo.release("prepare", "0.2.0"), /lacks older commits/);
  assert.equal(repo.read("CHANGELOG.md"), HEADER);
});

test("check needs notes, and files that agree", (t) => {
  const repo = repository(t, ["feat: one"]);
  repo.push();
  fails(repo.release("check", "v0.1.0"), /says nothing about 0\.1\.0/);
  const changelog = join(repo.dir, "CHANGELOG.md");
  writeFileSync(changelog, `${HEADER}\n## 0.1.0 (2027-01-01)\n\n${"x".repeat(120_001)}\n`);
  fails(repo.release("check", "v0.1.0"), /too long/);
  const manifest = join(repo.dir, "crates/agent/Cargo.toml");
  writeFileSync(manifest, repo.read("crates/agent/Cargo.toml").replace('"0.1.0"', '"0.4.0"'));
  fails(repo.release("check", "v0.1.0"), /different versions: 0\.4\.0, 0\.1\.0/);
});

test("check reports a missing origin/main as an error of its own", (t) => {
  const repo = repository(t, ["feat: one"]);
  fails(repo.release("check", "v0.1.0"), /merge-base/);
});

test("anything but a command with one argument prints the usage", (t) => {
  const repo = repository(t, ["feat: one"]);
  for (const args of [[], ["check"], ["publish", "v0.2.0"], ["check", "v0.2.0", "x"]]) {
    const result = repo.release(...args);
    assert.equal(result.status, 2);
    assert.match(result.stderr, /^usage:/);
  }
});

test("CHANGELOG.md holds a readable section for every version it names", () => {
  for (const [, version] of CHANGELOG.matchAll(/^## (\S+)/gm)) {
    parseReleaseVersion(version);
    assert.ok(extractSection(CHANGELOG, version), version);
  }
});
