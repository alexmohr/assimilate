// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { delimiter, join, matchesGlob } = require("node:path");

/**
 * What a version release publishes, without publishing it: the shape of
 * release.yml, and the scripts of publish-release.yml run against a `gh` that
 * only writes down how it was called.
 */
const GITHUB = join(__dirname, "..", "..");
const read = (name) => readFileSync(join(GITHUB, "workflows", name), "utf-8");
const code = (text) => text.replace(/^\s*#.*$/gm, "");
const RELEASE = code(read("release.yml"));
const PUBLISH = read("publish-release.yml");

/** The jobs of release.yml, by id. */
const JOBS = new Map(
  RELEASE.split(/^jobs:$/m)[1]
    .split(/^ {2}(?=[a-z-]+:$)/m)
    .slice(1)
    .map((job) => [job.slice(0, job.indexOf(":")), job]),
);

/** The `run` script of the step `name`, as the runner executes it. */
function script(name) {
  const step = PUBLISH.split(/^ {6}- /m).find((s) => s.startsWith(`name: ${name}\n`));
  assert.ok(step, `no step named "${name}"`);
  const line = step.match(/^ {8}run: ([^|\n].*)$/m);
  if (line) return line[1];
  const body = step.split(/^ {8}run: \|\n/m)[1];
  const lines = body.split("\n");
  const end = lines.findIndex((line) => line !== "" && !line.startsWith(" ".repeat(10)));
  return lines
    .slice(0, end === -1 ? undefined : end)
    .map((line) => line.slice(10))
    .join("\n");
}

test("only version tags start a release", () => {
  assert.match(RELEASE, /^on:\n {2}push:\n {4}tags: \["v\*"\]\n+(?=\S)/m);
});

test("the name of the tag reaches nothing but the check", () => {
  assert.equal(RELEASE.match(/github\.ref_name/g).length, 1);
  assert.match(JOBS.get("version"), /env:\n {10}TAG: \$\{\{ github\.ref_name \}\}/);
  assert.match(JOBS.get("version"), /run: node \.github\/scripts\/release\.js check "\$TAG"/);
  for (const [id, job] of JOBS) {
    if (id !== "version") assert.match(job, /needs: \[version\b/, id);
  }
});

test("no script of the release has an expression in it", () => {
  for (const text of [RELEASE, code(PUBLISH)]) {
    for (const [run] of text.matchAll(/^( +)run: (?:[^|>\n].*|[|>]\n(?:\1 {2}.*\n|\n)*)/gm)) {
      assert.doesNotMatch(run, /\$\{\{/);
    }
  }
});

test("each job may only do what it needs to", () => {
  assert.match(RELEASE, /^permissions:\n {2}contents: read\n+(?=\S)/m);
  const writes = (id) => (JOBS.get(id).match(/^ {6}\S+: write$/gm) ?? []).map((w) => w.trim());
  assert.deepEqual(Object.fromEntries([...JOBS.keys()].map((id) => [id, writes(id)])), {
    version: [],
    "build-agent": [],
    desktop: [],
    publish: ["packages: write"],
    "publish-demo": ["packages: write"],
    release: ["contents: write", "id-token: write", "attestations: write"],
  });
});

test("nothing is published before everything is built", () => {
  for (const id of ["publish", "publish-demo", "release"]) {
    const needs = JOBS.get(id).match(/needs: \[(.*)\]/)[1].split(", ");
    assert.ok(needs.includes("build-agent") && needs.includes("desktop"), id);
  }
  const release = JOBS.get("release").match(/needs: \[(.*)\]/)[1].split(", ");
  assert.ok(release.includes("publish") && release.includes("publish-demo"));
});

test("a release leaves the nightly's images alone", () => {
  assert.doesNotMatch(RELEASE, /nightly|rolling-tag|type=/);
  for (const id of ["publish", "publish-demo"]) {
    assert.match(JOBS.get(id), /tags: \$\{\{ needs\.version\.outputs\.image-tags \}\}/);
  }
});

/** The artifacts of the build workflows, with the files each one holds. */
const ARTIFACTS = {
  "desktop-x86_64-unknown-linux-gnu": [
    "assimilate-desktop-0.2.0-x86_64-unknown-linux-gnu.deb",
    "assimilate-desktop-0.2.0-x86_64-unknown-linux-gnu.rpm",
  ],
  "packages-amd64": [
    "assimilate-agent-0.2.0-linux-x86_64.deb",
    "assimilate-agent-0.2.0-linux-x86_64.rpm",
    "assimilate-server-0.2.0-linux-x86_64.deb",
    "assimilate-server-0.2.0-linux-x86_64.rpm",
  ],
  "packages-arm64": [
    "assimilate-agent-0.2.0-linux-aarch64.deb",
    "assimilate-agent-0.2.0-linux-aarch64.rpm",
    "assimilate-server-0.2.0-linux-aarch64.deb",
    "assimilate-server-0.2.0-linux-aarch64.rpm",
  ],
  "agent-x86_64": ["agent", "agent.minisig"],
  "agent-aarch64": ["agent", "agent.minisig"],
  "agent-windows-x86_64": ["assimilate-agent-0.2.0-x86_64-pc-windows-msvc.zip"],
  "agent-macos-aarch64": ["assimilate-agent-0.2.0-aarch64-apple-darwin.tar.gz"],
  "agent-macos-x86_64": ["assimilate-agent-0.2.0-x86_64-apple-darwin.tar.gz"],
};

test("a release carries the installers, packages and agents, all in SHA256SUMS", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "release-files-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  // What the download steps leave behind.
  const downloads = PUBLISH.split(/^ {6}- /m).filter((s) =>
    s.includes("actions/download-artifact@"),
  );
  for (const step of downloads) {
    const pattern = step.match(/^ {10}pattern: "?([^"\n]+)"?$/m)[1];
    const path = step.match(/^ {10}path: (\S+)$/m)[1];
    const flat = /^ {10}merge-multiple: true$/m.test(step);
    for (const [name, files] of Object.entries(ARTIFACTS)) {
      if (!matchesGlob(name, pattern)) continue;
      const target = flat ? join(dir, path) : join(dir, path, name);
      mkdirSync(target, { recursive: true });
      // "wx" fails when two artifacts hold a file of the same name.
      for (const file of files) writeFileSync(join(target, file), name, { flag: "wx" });
    }
  }
  const run = (name, cwd) => {
    const { status, stderr } = spawnSync("bash", ["-e", "-c", script(name)], {
      cwd,
      encoding: "utf-8",
      env: { PATH: process.env.PATH, AGENT_VERSION: "0.2.0" },
    });
    assert.equal(status, 0, stderr);
  };
  run("Name the agent binaries", dir);
  run("Write checksums", join(dir, "dist"));

  const expected = Object.values(ARTIFACTS)
    .flat()
    .filter((file) => file.startsWith("assimilate-"))
    .concat(
      ["x86_64", "aarch64"].flatMap((arch) => [
        `assimilate-agent-0.2.0-linux-${arch}`,
        `assimilate-agent-0.2.0-linux-${arch}.minisig`,
      ]),
    )
    .sort();
  const attached = readdirSync(join(dir, "dist")).sort();
  assert.deepEqual(attached, ["SHA256SUMS", ...expected].sort());
  const sums = readFileSync(join(dir, "dist", "SHA256SUMS"), "utf-8")
    .trim()
    .split("\n");
  assert.deepEqual(sums.map((line) => line.split("  ")[1]).sort(), expected);
  // Every one of them has provenance.
  const subject = PUBLISH.match(/^ {10}subject-path: (\S+)$/m)[1];
  for (const file of expected) assert.ok(matchesGlob(`dist/${file}`, subject), file);
});

test("the Linux packages are built before the release and the nightly need them", () => {
  const images = read("publish-images.yml");
  assert.match(
    images,
    /^ {10}name: packages-\$\{\{ matrix\.arch \}\}\n.*\n {10}if-no-files-found: error$/m,
  );
  assert.match(JOBS.get("publish"), /uses: \.\/\.github\/workflows\/publish-images\.yml/);
  const ci = read("ci.yml");
  const job = (id) => ci.split(/^ {2}(?=[a-z-]+:$)/m).find((text) => text.startsWith(`${id}:\n`));
  assert.match(job("nightly"), /uses: \.\/\.github\/workflows\/publish-images\.yml/);
  assert.match(job("nightly-release"), /uses: \.\/\.github\/workflows\/publish-release\.yml/);
  assert.match(job("nightly-release"), /needs: \[nightly, /);
});

/** Runs the notes and release steps, and returns the notes and `gh` calls. */
function publish(t, { nightly, exists, latest = "true", changelog }) {
  const dir = mkdtempSync(join(tmpdir(), "publish-release-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  cpSync(join(GITHUB, "scripts"), join(dir, ".github", "scripts"), { recursive: true });
  writeFileSync(join(dir, "CHANGELOG.md"), changelog ?? "");
  mkdirSync(join(dir, "dist"));
  writeFileSync(join(dir, "dist", "SHA256SUMS"), "");
  mkdirSync(join(dir, "bin"));
  // `gh release view` tells whether the release exists.
  writeFileSync(
    join(dir, "bin", "gh"),
    '#!/bin/sh\n[ "$2" = view ] && exit "$VIEW_STATUS"\necho "$*" >> "$CALLS"\n',
    { mode: 0o755 },
  );
  const calls = join(dir, "calls");
  const run = (name) =>
    spawnSync("bash", ["-e", "-c", script(name)], {
      cwd: dir,
      encoding: "utf-8",
      env: {
        PATH: `${join(dir, "bin")}${delimiter}${process.env.PATH}`,
        RUNNER_TEMP: dir,
        GITHUB_REPOSITORY: "o/r",
        GITHUB_SHA: "abc",
        OWNER: "o",
        CALLS: calls,
        VIEW_STATUS: exists ? "0" : "1",
        NIGHTLY: String(nightly),
        LATEST: latest,
        TAG: nightly ? "nightly" : "v0.2.0",
        IMAGE_TAG: nightly ? "nightly" : "0.2.0",
        VERSION: "0.2.0",
      },
    });
  const written = run("Write the release notes");
  if (written.status !== 0) return { written };
  const released = run("Create or update the release");
  assert.equal(released.status, 0, released.stderr);
  assert.ok(existsSync(calls));
  return {
    written,
    notes: readFileSync(join(dir, "notes.md"), "utf-8"),
    calls: readFileSync(calls, "utf-8").replaceAll(dir, "TMP").trim().split("\n"),
  };
}

const CHANGELOG = "# Changelog\n\n## 0.2.0 (2027-01-01)\n\n### Fixes\n\n- `$(id)` stays text\n";
const UPLOAD = "release upload v0.2.0 dist/SHA256SUMS --repo o/r --clobber";

test("a version release is a draft until its files are there", (t) => {
  const { notes, calls } = publish(t, { nightly: false, exists: false, changelog: CHANGELOG });
  assert.match(notes, /^### Fixes\n\n- `\$\(id\)` stays text\n\nContainer images:\n/);
  assert.match(notes, /`ghcr\.io\/o\/assimilate:0\.2\.0`/);
  assert.deepEqual(calls, [
    "release create v0.2.0 --repo o/r --verify-tag --draft --title v0.2.0 --notes-file TMP/notes.md",
    UPLOAD,
    "release edit v0.2.0 --repo o/r --draft=false --latest=true",
  ]);
});

test("publishing again keeps the notes, and the latest mark where it was", (t) => {
  const { calls } = publish(t, {
    nightly: false,
    exists: true,
    latest: "false",
    changelog: CHANGELOG,
  });
  assert.deepEqual(calls, [UPLOAD, "release edit v0.2.0 --repo o/r --draft=false --latest=false"]);
});

test("a version without notes is not released", (t) => {
  const { written } = publish(t, { nightly: false, exists: false, changelog: "# Changelog\n" });
  assert.notEqual(written.status, 0);
  assert.match(written.stderr, /says nothing about 0\.2\.0/);
});

test("the nightly needs no changelog and stays a prerelease", (t) => {
  const upload = "release upload nightly dist/SHA256SUMS --repo o/r --clobber";
  const created = publish(t, { nightly: true, exists: false });
  assert.match(created.notes, /^The latest build of `main`, at abc\./);
  assert.deepEqual(created.calls, [
    "release create nightly --repo o/r --verify-tag --prerelease --title Nightly --notes-file TMP/notes.md",
    upload,
  ]);
  const updated = publish(t, { nightly: true, exists: true });
  assert.deepEqual(updated.calls, [
    "release edit nightly --repo o/r --notes-file TMP/notes.md",
    upload,
  ]);
});
