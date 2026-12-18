// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const assert = require("node:assert/strict");
const { test } = require("node:test");
const fs = require("node:fs");
const path = require("node:path");

const { LICENSE_CORRECTIONS, evaluate, loadCorrections, parseAllowList, satisfies } = require("../check-npm-licenses.js");

const ROOT = path.join(__dirname, "..", "..", "..");
const allowed = new Set(["MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "ISC"]);
const lock = (packages) => ({ lockfileVersion: 3, packages: { "": { name: "app" }, ...packages } });

test("the allow list is read from deny.toml's [licenses] table only", () => {
  const toml = [
    "[advisories]",
    'ignore = ["RUSTSEC-0000-0000"]',
    "",
    "[licenses]",
    "version = 2",
    "allow = [",
    '    "MIT",',
    '    "Apache-2.0 WITH LLVM-exception",',
    "]",
    "",
    "[bans]",
    'deny = ["openssl"]',
  ].join("\n");
  assert.deepEqual([...parseAllowList(toml)], ["MIT", "Apache-2.0 WITH LLVM-exception"]);
});

test("a deny.toml without a [licenses] allow list is an error, not an empty policy", () => {
  assert.throws(() => parseAllowList("[bans]\n"), /no \[licenses\] table/);
  assert.throws(() => parseAllowList("[licenses]\nversion = 2\n"), /no allow list/);
  assert.throws(() => parseAllowList("[licenses]\nallow = []\n"), /empty/);
});

test("single identifiers must be on the list", () => {
  assert.equal(satisfies("MIT", allowed), true);
  assert.equal(satisfies("GPL-3.0-only", allowed), false);
});

test("OR needs one allowed side, AND needs both", () => {
  assert.equal(satisfies("(MIT OR GPL-3.0-only)", allowed), true);
  assert.equal(satisfies("GPL-3.0-only OR MIT", allowed), true);
  assert.equal(satisfies("MIT AND GPL-3.0-only", allowed), false);
  assert.equal(satisfies("MIT AND ISC", allowed), true);
  assert.equal(satisfies("(MIT AND ISC) OR GPL-3.0-only", allowed), true);
  assert.equal(satisfies("MIT AND (ISC OR GPL-3.0-only)", allowed), true);
});

test("AND binds tighter than OR", () => {
  // Read left to right without precedence, the last case would be
  // (GPL-3.0-only OR MIT) AND GPL-2.0-only; with it, it is
  // GPL-3.0-only OR (MIT AND GPL-2.0-only). Both are false, but the first two
  // are true only when AND groups first.
  assert.equal(satisfies("MIT OR GPL-3.0-only AND GPL-2.0-only", allowed), true);
  assert.equal(satisfies("GPL-3.0-only AND GPL-2.0-only OR MIT", allowed), true);
  assert.equal(satisfies("GPL-3.0-only OR MIT AND GPL-2.0-only", allowed), false);
});

test("WITH exceptions match the whole term", () => {
  assert.equal(satisfies("Apache-2.0 WITH LLVM-exception", allowed), true);
  assert.equal(satisfies("MIT WITH LLVM-exception", allowed), false);
});

test("commercial and missing licenses are rejected", () => {
  // The PrimeVue 5 case: a commercial license pointed at by file.
  assert.throws(() => satisfies("SEE LICENSE IN LICENSE.md", allowed), /not an SPDX/);
  assert.equal(satisfies("UNLICENSED", allowed), false);
  assert.throws(() => satisfies(undefined, allowed), /no license declared/);
  assert.throws(() => satisfies("", allowed), /no license declared/);
  assert.throws(() => satisfies({ type: "MIT" }, allowed), /no license declared/);
});

test("malformed expressions are rejected", () => {
  for (const expr of ["MIT OR", "(MIT", "MIT)", "AND MIT", "MIT ISC", "MIT WITH", "()"]) {
    assert.throws(() => satisfies(expr, allowed), /not an SPDX/, expr);
  }
});

test("a lockfile whose packages all use allowed licenses passes", () => {
  const r = evaluate(
    lock({
      "node_modules/a": { version: "1.0.0", license: "MIT" },
      "node_modules/@s/b": { version: "2.0.0", license: "(ISC OR GPL-3.0-only)", dev: true },
      "node_modules/a/node_modules/c": { version: "3.0.0", license: "Apache-2.0" },
    }),
    allowed,
  );
  assert.deepEqual(r, { ok: true, errors: [], checked: 3 });
});

test("every offending package is reported by name and version, dev ones too", () => {
  const r = evaluate(
    lock({
      "node_modules/primevue": { version: "5.0.6", license: "SEE LICENSE IN LICENSE.md" },
      "node_modules/x/node_modules/@s/gpl": { version: "1.0.0", license: "GPL-3.0-only", dev: true },
      "node_modules/nolicense": { version: "0.1.0" },
      "node_modules/fine": { version: "1.0.0", license: "MIT" },
    }),
    allowed,
  );
  assert.equal(r.ok, false);
  assert.equal(r.errors.length, 3);
  assert.match(r.errors[0], /^primevue@5\.0\.6: .*not an SPDX/);
  assert.match(r.errors[1], /^@s\/gpl@1\.0\.0: license "GPL-3\.0-only" is not on/);
  assert.match(r.errors[2], /^nolicense@0\.1\.0: no license declared/);
});

test("the project itself and workspace links are not checked as dependencies", () => {
  const r = evaluate(
    {
      packages: {
        "": { name: "app", license: "UNLICENSED" },
        "node_modules/local": { resolved: "packages/local", link: true },
        "packages/local": { name: "local", license: "UNLICENSED" },
      },
    },
    allowed,
  );
  assert.deepEqual(r, { ok: true, errors: [], checked: 0 });
});

test("a lockfile without a packages map fails", () => {
  assert.equal(evaluate({ lockfileVersion: 1, dependencies: {} }, allowed).ok, false);
  assert.equal(evaluate(null, allowed).ok, false);
});

test("a corrected package with no declared license passes under its corrected license", () => {
  assert.equal(LICENSE_CORRECTIONS["khroma@2.1.0"], "MIT");
  const r = evaluate(lock({ "node_modules/a/node_modules/khroma": { version: "2.1.0" } }), allowed);
  assert.deepEqual(r, { ok: true, errors: [], checked: 1 });
});

test("a correction covers its exact version only", () => {
  const r = evaluate(lock({ "node_modules/khroma": { version: "2.1.1" } }), allowed);
  assert.equal(r.ok, false);
  assert.deepEqual(r.errors, ["khroma@2.1.1: no license declared"]);
});

test("a correction never overrides a declared license", () => {
  const corrections = { "x@1.0.0": "MIT", "y@1.0.0": "MIT" };
  const r = evaluate(
    lock({
      "node_modules/x": { version: "1.0.0", license: "GPL-3.0-only" },
      "node_modules/y": { version: "1.0.0", license: "SEE LICENSE IN LICENSE.md" },
    }),
    allowed,
    corrections,
  );
  assert.equal(r.ok, false);
  assert.match(r.errors[0], /^x@1\.0\.0: license "GPL-3\.0-only" is not on/);
  assert.match(r.errors[1], /^y@1\.0\.0: .*not an SPDX/);
});

test("a corrected license must still be on the allow list", () => {
  const r = evaluate(lock({ "node_modules/z": { version: "1.0.0" } }), allowed, { "z@1.0.0": "GPL-3.0-only" });
  assert.deepEqual(r.errors, ['z@1.0.0: license "GPL-3.0-only" is not on deny.toml\'s allow list']);
});

test("a correction that does not cite the package's license file is rejected", () => {
  const cited = { license: "MIT", file: "license", evidence: "The MIT License (MIT)" };
  assert.deepEqual(loadCorrections({ "a@1.0.0": cited }), { "a@1.0.0": "MIT" });
  assert.throws(() => loadCorrections({ "a@1.0.0": { license: "MIT" } }), /a@1\.0\.0 has no "file"/);
  assert.throws(() => loadCorrections({ "a@1.0.0": { ...cited, evidence: " " } }), /has no "evidence"/);
  assert.throws(() => loadCorrections({ "a@1.0.0": "MIT" }), /has no "license"/);
});

test("the committed lockfiles pass the committed deny.toml policy", () => {
  const policy = parseAllowList(fs.readFileSync(path.join(ROOT, "deny.toml"), "utf-8"));
  for (const rel of ["frontend/package-lock.json", ".github/jscpd/package-lock.json"]) {
    const r = evaluate(JSON.parse(fs.readFileSync(path.join(ROOT, rel), "utf-8")), policy);
    assert.deepEqual(r.errors, [], rel);
    assert.ok(r.checked > 0, rel);
  }
});

test("CI runs the license gate on both npm lockfiles", () => {
  const ci = fs.readFileSync(path.join(ROOT, ".github", "workflows", "ci.yml"), "utf-8");
  assert.match(ci, /check-npm-licenses\.js[^\n]*deny\.toml[^\n]*frontend\/package-lock\.json/);
  assert.match(ci, /check-npm-licenses\.js[^\n]*\.github\/jscpd\/package-lock\.json/);
});
