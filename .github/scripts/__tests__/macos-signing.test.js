// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const {
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { delimiter, join } = require("node:path");

/**
 * How the macOS builds are signed, without a Mac or a certificate:
 * scripts/macos-signing.sh run against stand-ins for Apple's tools that write
 * down how they were called, and how the workflows call it. What Apple's own
 * tools make of it only shows in a build that has the secrets.
 */
const REPO = join(__dirname, "..", "..", "..");
const SCRIPT = join(REPO, "scripts", "macos-signing.sh");
const WORKFLOWS = join(REPO, ".github", "workflows");
const workflow = (name) => readFileSync(join(WORKFLOWS, name), "utf-8");

const IDENTITY = "0123456789ABCDEF0123456789ABCDEF01234567";
const SECRETS = {
  APPLE_CERTIFICATE: `${Buffer.from("the p12").toString("base64")}\n`,
  APPLE_CERTIFICATE_PASSWORD: "p12 password",
  APPLE_API_ISSUER: "issuer-id\n",
  APPLE_API_KEY_ID: "KEYID12345",
  APPLE_API_PRIVATE_KEY: "-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----",
};
const NAMES = Object.keys(SECRETS);

/** The answers of Apple's tools when everything is in order. */
const TOOLS = {
  security: `case "$1" in
  create-keychain) touch "$4" ;;
  delete-keychain) rm "$2" ;;
  import) cp "$2" "$RUNNER_TEMP/imported.p12" ;;
  list-keychains) [ "$4" = -s ] || printf '    "/login.keychain-db"\\n    "/a b.keychain-db"\\n' ;;
  find-identity) printf '%s\\n' "$IDENTITIES" ;;
esac`,
  codesign: `case "$1" in
  --display) printf '%s\\n' "$DETAILS" >&2 ;;
  --force) for path; do [ ! -f "$path" ] || printf signed >> "$path"; done ;;
esac`,
  xcrun: `case "$1 $2" in
  "notarytool submit") printf '{"id":"sub-1","status":"%s"}\\n' "$NOTARY_STATUS" ;;
  "notarytool log") echo "reasons" ;;
esac`,
  spctl: `printf '%s\\n' "$VERDICT" >&2; exit "$SPCTL_STATUS"`,
  ditto: `eval "touch \\"\\\${$#}\\""`,
  sleep: ":",
};
const ANSWERS = {
  IDENTITIES: `  1) ${IDENTITY} "Developer ID Application: Jo (TEAM123456)"\n     1 valid identities found`,
  DETAILS: [
    "CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1",
    "Authority=Developer ID Application: Jo (TEAM123456)",
    "Timestamp=1 Jan 2027 at 00:00:00",
  ].join("\n"),
  NOTARY_STATUS: "Accepted",
  VERDICT: "x: accepted\nsource=Notarized Developer ID",
  SPCTL_STATUS: "0",
};

/** A runner whose Apple tools are the stand-ins. */
function runner(t) {
  const temp = realpathSync(mkdtempSync(join(tmpdir(), "macos-signing-")));
  t.after(() => rmSync(temp, { recursive: true, force: true }));
  const bin = join(temp, "bin");
  const calls = join(temp, "calls");
  mkdirSync(bin);
  for (const [name, body] of Object.entries(TOOLS)) {
    const log = `{ printf '%s' ${name}; printf ' [%s]' "$@"; echo; } >> "$CALLS"`;
    writeFileSync(join(bin, name), `#!/bin/bash\n${log}\n${body}\n`, { mode: 0o755 });
  }
  const read = (name) => (existsSync(join(temp, name)) ? readFileSync(join(temp, name), "utf-8") : "");
  const run = (args, env = {}) => {
    rmSync(calls, { force: true });
    const { status, stdout, stderr } = spawnSync(SCRIPT, args, {
      cwd: temp,
      encoding: "utf-8",
      env: {
        PATH: `${bin}${delimiter}${process.env.PATH}`,
        CALLS: calls,
        RUNNER_TEMP: temp,
        GITHUB_OUTPUT: join(temp, "output"),
        GITHUB_ENV: join(temp, "env"),
        APPLE_SIGNING_IDENTITY: IDENTITY,
        APPLE_API_KEY: "KEYID12345",
        APPLE_API_ISSUER: "issuer-id",
        APPLE_API_KEY_PATH: "/key.p8",
        ...ANSWERS,
        ...env,
      },
    });
    const called = read("calls").replaceAll(temp, "TMP").trim().split("\n");
    return { status, stderr, output: stdout + stderr, stdout, calls: called };
  };
  return { temp, run, read };
}

/** A program's first bytes, enough for `file` to know it. */
function program(...path) {
  mkdirSync(join(...path, ".."), { recursive: true });
  const header = Buffer.alloc(32);
  header.writeUInt32LE(0xfeedfacf, 0);
  header.writeUInt32LE(0x0100000c, 4);
  header.writeUInt32LE(2, 12);
  writeFileSync(join(...path), header, { mode: 0o755 });
}

/** borg as BorgBackup packs it: a program, a library and Python's framework. */
function borg(dir) {
  program(dir, "borg.exe");
  program(dir, "_internal", "lib one.dylib");
  writeFileSync(join(dir, "_internal", "base_library.zip"), "PK");
  const framework = join(dir, "_internal", "Python.framework");
  program(framework, "Versions", "3.11", "Python");
  symlinkSync("3.11", join(framework, "Versions", "Current"));
  symlinkSync("Python.framework/Versions/3.11/Python", join(dir, "_internal", "Python"));
}

const present = (names) =>
  Object.fromEntries(NAMES.map((name) => [name, String(names.includes(name))]));

test("without any Apple secret the build is not signed, and says so", (t) => {
  const { run, read } = runner(t);
  const { status, output, calls } = run(["check"], present([]));
  assert.equal(status, 0, output);
  assert.match(output, /^::notice::.*not signed/);
  assert.equal(read("output"), "enabled=false\n");
  assert.deepEqual(calls, [""]);
});

test("with every Apple secret the build is signed", (t) => {
  const { run, read } = runner(t);
  const { status, output } = run(["check"], present(NAMES));
  assert.equal(status, 0, output);
  assert.equal(output, "");
  assert.equal(read("output"), "enabled=true\n");
});

test("a missing Apple secret stops the build and is named", (t) => {
  const { run, read } = runner(t);
  for (const missing of [...NAMES.map((name) => [name]), NAMES.slice(1)]) {
    const { status, output } = run(["check"], present(NAMES.filter((n) => !missing.includes(n))));
    assert.equal(status, 1);
    assert.match(output, /^::error::/);
    assert.ok(output.includes(`Missing: ${missing.join(" ")}. `), output);
  }
  assert.equal(read("output"), "");
});

test("the certificate goes into a keychain of its own, which cleanup deletes", (t) => {
  const { temp, run, read } = runner(t);
  const { status, output, calls } = run(["setup"], SECRETS);
  assert.equal(status, 0, output);
  assert.equal(read("imported.p12"), "the p12");
  assert.deepEqual(readdirSync(join(temp, "macos-signing")).sort(), [
    "AuthKey.p8",
    "signing.keychain-db",
  ]);
  const key = join(temp, "macos-signing", "AuthKey.p8");
  assert.equal(readFileSync(key, "utf-8"), `${SECRETS.APPLE_API_PRIVATE_KEY}\n`);
  assert.equal(statSync(key).mode & 0o077, 0);
  assert.equal(
    read("env"),
    [
      `APPLE_SIGNING_IDENTITY=${IDENTITY}`,
      "APPLE_API_KEY=KEYID12345",
      "APPLE_API_ISSUER=issuer-id",
      `APPLE_API_KEY_PATH=${key}`,
      "",
    ].join("\n"),
  );
  // The keychains that were there stay in the search list.
  const keychain = "[TMP/macos-signing/signing.keychain-db]";
  assert.ok(
    calls.includes(
      `security [list-keychains] [-d] [user] [-s] ${keychain} [/login.keychain-db] [/a b.keychain-db]`,
    ),
    calls.join("\n"),
  );

  const cleaned = run(["cleanup"]);
  assert.equal(cleaned.status, 0, cleaned.output);
  assert.deepEqual(cleaned.calls, [`security [delete-keychain] ${keychain}`]);
  assert.ok(!existsSync(join(temp, "macos-signing")));
  assert.equal(run(["cleanup"]).status, 0);
});

test("a line break after the certificate password is dropped, a space in it is not", (t) => {
  for (const end of ["", "\n", "\r\n"]) {
    const { run } = runner(t);
    const { status, output, calls } = run(["setup"], {
      ...SECRETS,
      APPLE_CERTIFICATE_PASSWORD: `p12 password${end}`,
    });
    assert.equal(status, 0, output);
    assert.ok(calls.join("\n").includes(" [-P] [p12 password] [-T] "), calls.join("\n"));
  }
});

test("setting up the certificate logs no secret", (t) => {
  const { run } = runner(t);
  const { output, calls } = run(["setup"], SECRETS);
  const password = calls.join("\n").match(/\[create-keychain\] \[-p\] \[([0-9a-f]{64})\]/)[1];
  for (const secret of [...Object.values(SECRETS), "secret", password]) {
    assert.ok(!output.includes(secret.trim()), output);
  }
});

test("an unusable secret is named, and the certificate file never stays", (t) => {
  const cases = [
    [{ APPLE_CERTIFICATE_PASSWORD: "" }, /APPLE_CERTIFICATE_PASSWORD is empty/],
    [{ APPLE_API_PRIVATE_KEY: "KEYID12345" }, /APPLE_API_PRIVATE_KEY is not the content/],
    [{ APPLE_CERTIFICATE: "%%%" }, /APPLE_CERTIFICATE is not base64/],
    [{ IDENTITIES: "     0 valid identities found" }, /no valid 'Developer ID Application'/],
    [
      { IDENTITIES: `  1) ${IDENTITY} "Apple Development: Jo (TEAM123456)"` },
      /no valid 'Developer ID Application'/,
    ],
  ];
  for (const [env, message] of cases) {
    const { temp, run, read } = runner(t);
    const { status, output } = run(["setup"], { ...SECRETS, ...env });
    assert.equal(status, 1);
    assert.match(output, message);
    assert.equal(read("env"), "");
    assert.ok(!existsSync(join(temp, "macos-signing", "certificate.p12")));
    assert.equal(run(["cleanup"]).status, 0);
    assert.ok(!existsSync(join(temp, "macos-signing")));
  }
});

test("a certificate that can't be imported stops the build", (t) => {
  const { temp, run } = runner(t);
  writeFileSync(join(temp, "bin", "security"), '#!/bin/bash\n[ "$1" != import ]\n');
  const { status, output } = run(["setup"], SECRETS);
  assert.equal(status, 1);
  assert.match(output, /::error::The certificate can't be imported/);
});

test("every program is signed for notarization, and borg's Python as a framework", (t) => {
  const { temp, run } = runner(t);
  borg(join(temp, "borg"));
  program(temp, "postgres", "bin", "postgres");
  const { status, output, calls } = run(["sign", join(temp, "postgres"), join(temp, "borg")]);
  assert.equal(status, 0, output);
  const options =
    "codesign [--force] [--options] [runtime] [--timestamp] " +
    `[--keychain] [TMP/macos-signing/signing.keychain-db] [--sign] [${IDENTITY}] `;
  assert.equal(calls.length, 2);
  assert.equal(calls[0], `${options}[TMP/postgres/bin/postgres]`);
  assert.ok(calls[1].startsWith(options));
  assert.deepEqual(calls[1].slice(options.length).match(/\[[^\]]+\]/g).sort(), [
    "[TMP/borg/_internal/Python.framework]",
    "[TMP/borg/_internal/lib one.dylib]",
    "[TMP/borg/borg.exe]",
  ]);
});

test("a folder without programs is an error, not an unsigned build", (t) => {
  const { temp, run } = runner(t);
  mkdirSync(join(temp, "empty"));
  for (const args of [
    ["sign", join(temp, "empty")],
    ["verify-app", join(temp, "empty"), "x.dmg"],
  ]) {
    assert.equal(run(args).status, 1);
  }
});

const NOTARY = "[--key] [/key.p8] [--key-id] [KEYID12345] [--issuer] [issuer-id]";

test("the disk image is notarized and stapled", (t) => {
  const { run } = runner(t);
  const { status, output, calls } = run(["notarize-dmg", "a.dmg"]);
  assert.equal(status, 0, output);
  assert.deepEqual(calls, [
    `xcrun [notarytool] [submit] [a.dmg] [--wait] [--output-format] [json] ${NOTARY}`,
    "xcrun [stapler] [staple] [a.dmg]",
  ]);
});

test("a refused notarization stops the build with Apple's reasons", (t) => {
  const { run } = runner(t);
  const { status, output, calls } = run(["notarize-dmg", "a.dmg"], { NOTARY_STATUS: "Invalid" });
  assert.equal(status, 1);
  assert.match(output, /^reasons\n::error::Apple did not notarize a\.dmg/m);
  assert.equal(calls[1], `xcrun [notarytool] [log] [sub-1] ${NOTARY}`);
  assert.equal(calls.length, 2);
});

test("a notarization that can't be stapled is tried again, then stops the build", (t) => {
  const { temp, run } = runner(t);
  const stub = readFileSync(join(temp, "bin", "xcrun"), "utf-8");
  writeFileSync(join(temp, "bin", "xcrun"), `${stub}[ "$1" != stapler ]\n`);
  const { status, calls } = run(["notarize-dmg", "a.dmg"]);
  assert.equal(status, 1);
  assert.equal(calls.filter((call) => call.startsWith("xcrun [stapler]")).length, 5);
});

test("the finished app is checked the way a user's Mac does it", (t) => {
  const { temp, run } = runner(t);
  const app = join(temp, "Assimilate.app");
  borg(join(app, "Contents", "Resources", "borg"));
  const { status, output, calls } = run(["verify-app", app, "a.dmg"]);
  assert.equal(status, 0, output);
  assert.match(output, /^3 programs and libraries in /m);
  for (const call of [
    "codesign [--verify] [--deep] [--strict] [--verbose=2] [TMP/Assimilate.app]",
    "codesign [--verify] [--strict] [--verbose=2] [a.dmg]",
    "xcrun [stapler] [validate] [TMP/Assimilate.app]",
    "xcrun [stapler] [validate] [a.dmg]",
    "spctl [--assess] [--verbose=4] [--type] [execute] [TMP/Assimilate.app]",
    "spctl [--assess] [--verbose=4] [--type] [open] [--context] [context:primary-signature] [a.dmg]",
  ]) {
    assert.ok(calls.includes(call), `${call}\n\n${calls.join("\n")}`);
  }
});

test("an app that Apple or a Mac would refuse stops the build", (t) => {
  const { temp, run } = runner(t);
  const app = join(temp, "Assimilate.app");
  program(app, "Contents", "MacOS", "app");
  const without = (line) => ({
    DETAILS: ANSWERS.DETAILS.split("\n")
      .filter((l) => !l.startsWith(line))
      .join("\n"),
  });
  const cases = [
    [without("Authority="), /not signed with the Developer ID/],
    [without("Timestamp="), /has no timestamp/],
    [{ DETAILS: ANSWERS.DETAILS.replace("(runtime)", "(adhoc)") }, /without the hardened runtime/],
    [{ VERDICT: "x: rejected", SPCTL_STATUS: "3" }, /Gatekeeper rejects /],
    [{ VERDICT: "x: accepted\nsource=Developer ID" }, /does not see .* as notarized/],
  ];
  for (const [env, message] of cases) {
    const { status, output } = run(["verify-app", app, "a.dmg"], env);
    assert.equal(status, 1, output);
    assert.match(output, message);
  }
  const off = run(["verify-app", app, "a.dmg"], {
    VERDICT: "x: accepted\noverride=security disabled",
  });
  assert.equal(off.status, 0, off.output);
  assert.match(off.output, /^::warning::Gatekeeper is off/m);
});

test("an agent archive is signed and notarized, and keeps its layout", (t) => {
  const { temp, run } = runner(t);
  const root = join(temp, "packed", "assimilate-agent");
  program(root, "assimilate-agent");
  borg(join(root, "borg"));
  const archive = join(temp, "agent.tar.gz");
  const tar = (...args) => assert.equal(spawnSync("tar", args).status, 0);
  tar("-czf", archive, "-C", join(temp, "packed"), "assimilate-agent");
  const { status, output, calls } = run(["agent", archive]);
  assert.equal(status, 0, output);

  const position = (start) => calls.findIndex((call) => call.startsWith(start));
  const order = [
    position("codesign [--force]"),
    position("codesign [--display]"),
    position("ditto "),
    position("xcrun [notarytool] [submit]"),
    position("codesign [--verify] [--strict] [--check-notarization] [-R=notarized]"),
  ];
  assert.ok(!order.includes(-1), calls.join("\n"));
  assert.deepEqual(order, order.toSorted((a, b) => a - b));

  mkdirSync(join(temp, "unpacked"));
  tar("-xzf", archive, "-C", join(temp, "unpacked"));
  const unpacked = join(temp, "unpacked", "assimilate-agent");
  for (const path of ["assimilate-agent", join("borg", "borg.exe")]) {
    assert.match(readFileSync(join(unpacked, path), "latin1"), /signed$/);
    assert.ok(statSync(join(unpacked, path)).mode & 0o100);
  }
  assert.ok(lstatSync(join(unpacked, "borg", "_internal", "Python")).isSymbolicLink());
  assert.deepEqual(readdirSync(join(temp, "unpacked")), ["assimilate-agent"]);
  assert.deepEqual(
    readdirSync(temp).filter((name) => name.startsWith("agent-signing.")),
    [],
  );
});

test("an unknown command prints the usage", (t) => {
  const { run } = runner(t);
  for (const args of [[], ["sing"], ["sign"], ["notarize-dmg"], ["check", "x"]]) {
    const { status, stderr } = run(args);
    assert.equal(status, 2);
    assert.match(stderr, /^macos-signing\.sh check /);
  }
});

/** The steps of `text`, by name. A name may be there once only. */
function steps(text) {
  const found = text
    .split(/^ {6}- /m)
    .slice(1)
    .filter((step) => step.startsWith("name: "))
    .map((step) => [step.slice("name: ".length, step.indexOf("\n")), step]);
  return new Map(found);
}

/** build-desktop.yml, and the macOS job of build-agent.yml. */
const BUILDS = {
  "build-desktop.yml": workflow("build-desktop.yml"),
  "build-agent.yml": workflow("build-agent.yml").split(/^ {2}build-macos:$/m)[1],
};
const ENABLED = "steps.signing.outputs.enabled == 'true'";

test("only the setup step gets the secrets, and only of a build that is signed", () => {
  for (const [file, text] of Object.entries(BUILDS)) {
    const uses = [...steps(text)].filter(([, step]) => step.includes("secrets.APPLE_"));
    assert.deepEqual(
      uses.map(([name]) => name),
      ["Check whether the macOS build is signed", "Set up the Apple certificate and API key"],
      file,
    );
    const [[, check], [, setup]] = uses;
    assert.match(check, /^ {8}id: signing$/m);
    assert.ok(setup.includes(`\n        if: ${ENABLED}\n`), file);
    for (const name of NAMES) {
      assert.ok(check.includes(`\n          ${name}: \${{ secrets.${name} != '' }}\n`), name);
      assert.ok(setup.includes(`\n          ${name}: \${{ secrets.${name} }}\n`), name);
    }
    assert.equal(text.match(/secrets\.APPLE_/g).length, 2 * NAMES.length, file);
  }
});

test("every step that signs is skipped without the secrets, and the keychain always goes", () => {
  for (const [file, text] of Object.entries(BUILDS)) {
    const calls = [...steps(text).values()].filter((step) => step.includes("macos-signing.sh"));
    assert.match(calls[0], /macos-signing\.sh check\n/, file);
    for (const step of calls.slice(1)) assert.ok(step.includes(ENABLED), step);
    const names = calls.map((step) => step.match(/macos-signing\.sh ([a-z-]+)/)[1]);
    assert.ok(names.indexOf("setup") < names.indexOf("cleanup"), file);
    assert.ok(
      calls[names.indexOf("cleanup")].includes(`\n        if: always() && ${ENABLED}\n`),
      file,
    );
  }
});

test("no pull request's code runs with the Apple secrets", () => {
  const main = "github.event_name == 'push' && github.ref == 'refs/heads/main'";
  const ci = workflow("ci.yml");
  assert.doesNotMatch(ci, /secrets: inherit/);
  const passed = ci.split("\n").filter((line) => line.includes("secrets.APPLE_"));
  const expected = NAMES.map((name) => `      ${name}: \${{ ${main} && secrets.${name} || '' }}`);
  assert.deepEqual(passed, [...expected, ...expected]);
  const users = readdirSync(WORKFLOWS).filter((name) => workflow(name).includes("APPLE_"));
  assert.deepEqual(users.sort(), ["build-agent.yml", "build-desktop.yml", "ci.yml", "release.yml"]);
});

test("a release checks the Apple secrets before it builds, and builds with them", () => {
  const release = workflow("release.yml");
  const check = steps(release).get("Check that the Apple secrets are complete");
  assert.match(check, /run: scripts\/macos-signing\.sh check\n/);
  for (const name of NAMES) {
    assert.ok(check.includes(`${name}: \${{ secrets.${name} != '' }}\n`), name);
    assert.equal(release.split(`\n      ${name}: \${{ secrets.${name} }}\n`).length, 3, name);
  }
});

test("a signed app has borg where the unsigned one has it, with its links", () => {
  const config = (name) => JSON.parse(readFileSync(join(REPO, "desktop", name), "utf-8")).bundle;
  const [path, target] = Object.entries(config("tauri.bundle.conf.json").resources).find(
    ([source]) => source.endsWith("/borg/"),
  );
  const signed = config("tauri.macos-signed.conf.json");
  // Tauri merges the files as RFC 7396 says: null takes the entry away.
  assert.deepEqual(signed.resources, { [path]: null });
  const strip = (name) => name.replace(/\/$/, "");
  assert.deepEqual(signed.macOS, { files: { [`Resources/${strip(target)}`]: strip(path) } });
});
