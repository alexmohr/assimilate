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
  rmSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { delimiter, join } = require("node:path");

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

/** The `run: |` script of the step `name` in `workflow`, as the runner executes it. */
function script(name, workflow = PUBLISH) {
  const step = workflow.split(/^ {6}- /m).find((s) => s.startsWith(`name: ${name}\n`));
  assert.ok(step, `no step named "${name}"`);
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

test("a release without the signing key stops before it builds", () => {
  const check = script("Check that the release can be signed", JOBS.get("version"));
  const run = (AGENT_SIGNING_KEY, AGENT_SIGNING_PUBLIC_KEY) =>
    spawnSync("bash", ["-e", "-c", check], {
      env: { PATH: process.env.PATH, AGENT_SIGNING_KEY, AGENT_SIGNING_PUBLIC_KEY },
      encoding: "utf-8",
    });
  assert.equal(run("key", "pub").status, 0);
  for (const missing of [run("", "pub"), run("key", ""), run("", "")]) {
    assert.equal(missing.status, 1);
    assert.match(missing.stdout, /^::error::/);
  }
});

/** Runs the signing step with a `rsign` that keeps the key file it was given. */
function signAgent(secret) {
  const dir = mkdtempSync(join(tmpdir(), "sign-agent-"));
  try {
    writeFileSync(
      join(dir, "rsign"),
      '#!/bin/sh\nif [ "$1" = sign ]; then cp "$4" "$RUNNER_TEMP/used.key"; fi\n',
      { mode: 0o755 },
    );
    writeFileSync(join(dir, "git"), "#!/bin/sh\necho 7\n", { mode: 0o755 });
    const run = spawnSync("bash", ["-e", "-c", script("Sign agent binary", read("build-agent.yml"))], {
      env: {
        PATH: `${dir}${delimiter}${process.env.PATH}`,
        RUNNER_TEMP: dir,
        AGENT_SIGNING_KEY: secret,
        ASSIMILATE_RELEASE_PUBLIC_KEY: "RWpublic",
        VERSION: "0.2.0",
        ARCH: "x86_64",
      },
      encoding: "utf-8",
    });
    const used = join(dir, "used.key");
    return {
      ...run,
      key: existsSync(used) ? readFileSync(used, "utf-8") : null,
      left: existsSync(join(dir, "agent-signing.key")),
    };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("the agent is signed however the key file was pasted into the secret", () => {
  const encoded = `RWQAAEIy${"A".repeat(204)}`;
  const comment = "untrusted comment: rsign encrypted secret key";
  for (const secret of [
    `${comment}\n${encoded}\n`,
    `${comment}\r\n${encoded}\r\n`,
    `${comment} ${encoded}`,
    encoded,
  ]) {
    const signed = signAgent(secret);
    assert.equal(signed.status, 0, signed.stderr);
    assert.equal(signed.key, `untrusted comment: agent signing key\n${encoded}\n`);
    assert.equal(signed.left, false);
  }
});

test("a secret without a secret key stops the build and says so, without showing it", () => {
  for (const secret of ["untrusted comment: rsign encrypted secret key", `RW${"B".repeat(54)}`]) {
    const refused = signAgent(secret);
    assert.equal(refused.status, 1);
    assert.match(refused.stdout, /^::error::AGENT_SIGNING_KEY holds no minisign secret key/);
    assert.equal(refused.key, null);
    assert.ok(!(refused.stdout + refused.stderr).includes(secret));
  }
});

test("every agent build gets the public key, from the secret", () => {
  const pass = /^ {6}AGENT_SIGNING_PUBLIC_KEY: \$\{\{ secrets\.AGENT_SIGNING_PUBLIC_KEY \}\}$/m;
  assert.match(JOBS.get("build-agent"), pass);
  assert.match(read("ci.yml"), pass);
  assert.match(read("build-agent.yml"), /^ {6}AGENT_SIGNING_PUBLIC_KEY:\n {8}description:/m);
  for (const name of ["ci.yml", "build-agent.yml", "release.yml"]) {
    assert.doesNotMatch(read(name), /vars\.AGENT_SIGNING/, name);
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
    const needs = JOBS.get(id)
      .match(/needs: \[(.*)\]/)[1]
      .split(", ");
    assert.ok(needs.includes("build-agent") && needs.includes("desktop"), id);
  }
  const release = JOBS.get("release")
    .match(/needs: \[(.*)\]/)[1]
    .split(", ");
  assert.ok(release.includes("publish") && release.includes("publish-demo"));
});

test("a release has the installers and the Linux packages", () => {
  const uploads = ["build-desktop.yml", "publish-images.yml"].map(
    (name) =>
      code(read(name))
        .match(/^ {10}name: ([a-z]+)-\$\{\{.*\}\}$/gm)
        ?.map((n) => n.trim()) ?? [],
  );
  assert.ok(
    uploads[0].some((name) => name.startsWith("name: desktop-")),
    uploads[0].join(),
  );
  assert.ok(
    uploads[1].some((name) => name.startsWith("name: packages-")),
    uploads[1].join(),
  );
  assert.match(
    code(PUBLISH),
    /^ {10}pattern: "\{desktop,packages\}-\*"\n {10}merge-multiple: true\n {10}path: dist$/m,
  );
});

test("a release leaves the nightly's images alone", () => {
  assert.doesNotMatch(RELEASE, /nightly|rolling-tag|type=/);
  for (const id of ["publish", "publish-demo"]) {
    assert.match(JOBS.get(id), /tags: \$\{\{ needs\.version\.outputs\.image-tags \}\}/);
  }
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
