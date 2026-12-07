// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// License gate for npm lockfiles: the npm counterpart of `cargo deny check
// licenses`.
//
// Every package in the lockfile (dev dependencies included, as cargo-deny
// checks every crate) must declare an SPDX license expression that the
// `[licenses] allow` list in deny.toml satisfies, so Rust and npm share one
// license policy. A package with no license, a non-SPDX value such as
// "SEE LICENSE IN LICENSE.md" or "UNLICENSED", or a license outside that list
// fails the check. There is deliberately no exception list.
//
// Usage: node check-npm-licenses.js <deny.toml> <package-lock.json>...

const fs = require("node:fs");

/** Read the `allow` array of the `[licenses]` table from deny.toml text. */
function parseAllowList(denyToml) {
  const section = denyToml.match(/^\[licenses\][^\n]*\n([\s\S]*?)(?=^\[|(?![\s\S]))/m);
  if (!section) throw new Error("deny.toml has no [licenses] table");
  const allow = section[1].match(/^allow\s*=\s*\[([\s\S]*?)\]/m);
  if (!allow) throw new Error("deny.toml [licenses] has no allow list");
  const ids = [...allow[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  if (ids.length === 0) throw new Error("deny.toml [licenses] allow list is empty");
  return new Set(ids);
}

const LICENSE_ID = /^[A-Za-z0-9][A-Za-z0-9.+-]*$/;

/** Split an SPDX expression into identifiers, operators and parentheses. */
function tokenize(expression) {
  return expression
    .replace(/[()]/g, " $& ")
    .trim()
    .split(/\s+/)
    .filter(Boolean);
}

/**
 * Decide whether an SPDX license expression is satisfied by `allowed`.
 * `A OR B` needs either side allowed, `A AND B` needs both, and
 * `A WITH exception` is matched as the whole term, as cargo-deny lists it.
 * Throws on anything that is not a well-formed SPDX expression.
 */
function satisfies(expression, allowed) {
  if (typeof expression !== "string" || expression.trim() === "") {
    throw new Error("no license declared");
  }
  const tokens = tokenize(expression);
  let pos = 0;
  const peek = () => tokens[pos];
  const malformed = () => new Error(`"${expression}" is not an SPDX license expression`);

  function term() {
    if (peek() === "(") {
      pos += 1;
      const value = orExpr();
      if (tokens[pos] !== ")") throw malformed();
      pos += 1;
      return value;
    }
    const id = tokens[pos];
    if (id === undefined || !LICENSE_ID.test(id) || ["AND", "OR", "WITH"].includes(id)) {
      throw malformed();
    }
    pos += 1;
    if (peek() === "WITH") {
      const exception = tokens[pos + 1];
      if (exception === undefined || !LICENSE_ID.test(exception)) throw malformed();
      pos += 2;
      return allowed.has(`${id} WITH ${exception}`);
    }
    return allowed.has(id);
  }
  function andExpr() {
    let value = term();
    while (peek() === "AND") {
      pos += 1;
      value = term() && value;
    }
    return value;
  }
  function orExpr() {
    let value = andExpr();
    while (peek() === "OR") {
      pos += 1;
      value = andExpr() || value;
    }
    return value;
  }

  const result = orExpr();
  if (pos !== tokens.length) throw malformed();
  return result;
}

/** The package name of a lockfile `packages` key ("node_modules/a/node_modules/@b/c" -> "@b/c"). */
function packageName(key) {
  return key.slice(key.lastIndexOf("node_modules/") + "node_modules/".length);
}

/**
 * Check every installed package of a lockfile (v2/v3 `packages` map).
 * Returns { ok, errors, checked } so callers and tests never parse output.
 */
function evaluate(lock, allowed) {
  const packages = lock && lock.packages;
  if (!packages || typeof packages !== "object") {
    return { ok: false, errors: ["lockfile has no packages map (lockfileVersion 2+ required)"], checked: 0 };
  }
  const errors = [];
  let checked = 0;
  for (const [key, meta] of Object.entries(packages)) {
    // "" is the project itself; links point at a workspace folder whose own
    // entry is checked under its real path.
    if (key === "" || !key.includes("node_modules/") || (meta && meta.link)) continue;
    checked += 1;
    const name = packageName(key);
    const version = meta && meta.version ? `@${meta.version}` : "";
    const license = meta ? meta.license : undefined;
    try {
      if (!satisfies(license, allowed)) {
        errors.push(`${name}${version}: license "${license}" is not on deny.toml's allow list`);
      }
    } catch (e) {
      errors.push(`${name}${version}: ${e.message}`);
    }
  }
  return { ok: errors.length === 0, errors, checked };
}

function main(argv) {
  const [denyPath, ...lockPaths] = argv;
  if (!denyPath || lockPaths.length === 0) {
    console.error("usage: check-npm-licenses.js <deny.toml> <package-lock.json>...");
    return 2;
  }
  const allowed = parseAllowList(fs.readFileSync(denyPath, "utf-8"));
  let ok = true;
  for (const lockPath of lockPaths) {
    const result = evaluate(JSON.parse(fs.readFileSync(lockPath, "utf-8")), allowed);
    for (const e of result.errors) console.error(`::error file=${lockPath}::${e}`);
    if (result.ok) console.log(`${lockPath}: all ${result.checked} packages use allowed licenses.`);
    ok = ok && result.ok;
  }
  return ok ? 0 : 1;
}

module.exports = { evaluate, parseAllowList, satisfies };

if (require.main === module) process.exit(main(process.argv.slice(2)));
