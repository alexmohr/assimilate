// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// The version numbers of releases, and the files of the repository that carry
// one. A release is always X.Y.0: the builds of `main` count their commits in
// the last number (the crate-version action), so X.Y.1 and up are nightlies.

const TAG_PREFIX = "v";

/** SemVer without a pre-release or build part, which no release has. */
const VERSION = /^(0|[1-9]\d{0,5})\.(0|[1-9]\d{0,5})\.(0|[1-9]\d{0,5})$/;

/** `text` as `[major, minor, patch]`, or null unless it is exactly a version. */
function parseVersion(text) {
  const match = VERSION.exec(text);
  return match && match.slice(1).map(Number);
}

/** The numbers of a release version. Throws for anything else. */
function parseReleaseVersion(text) {
  const numbers = parseVersion(text);
  if (!numbers) {
    throw new Error(`${JSON.stringify(text)} is not a version such as 0.2.0`);
  }
  if (numbers[2] !== 0) {
    throw new Error(`${text}: a release ends in .0, the last number counts the builds of main`);
  }
  return numbers;
}

/** The version a release tag names. Throws unless it is `v` and a version. */
function versionOfTag(tag) {
  if (!tag.startsWith(TAG_PREFIX)) {
    throw new Error(`${JSON.stringify(tag)} is not a release tag such as v0.2.0`);
  }
  const version = tag.slice(TAG_PREFIX.length);
  parseReleaseVersion(version);
  return version;
}

/** Below, at or above zero, as `a` is older than, equal to or newer than `b`. */
function compareVersions(a, b) {
  const left = parseVersion(a);
  const right = parseVersion(b);
  return left[0] - right[0] || left[1] - right[1] || left[2] - right[2];
}

/** The newest release among `tags`, as a version, or null. */
function newestRelease(tags) {
  const versions = tags
    .filter((tag) => tag.startsWith(TAG_PREFIX))
    .map((tag) => tag.slice(TAG_PREFIX.length))
    .filter((version) => parseVersion(version));
  return versions.sort(compareVersions).at(-1) ?? null;
}

const manifest = (path) => ({ path, patterns: [/^(version = ")([^"]+)(")$/m] });

/** The entries of our own crates, which have no `source`. */
const lockfile = (path, crates) => ({
  path,
  patterns: crates.map(
    (name) => new RegExp(`^(name = "${name}"\\nversion = ")([^"]+)("\\n)(?!source)`, "m"),
  ),
});

/** Every place with the version, as `(before)(version)(after)`. */
const VERSION_FILES = Object.freeze([
  manifest("crates/agent/Cargo.toml"),
  manifest("crates/desktop-core/Cargo.toml"),
  manifest("crates/server/Cargo.toml"),
  manifest("crates/shared/Cargo.toml"),
  manifest("desktop/Cargo.toml"),
  lockfile("Cargo.lock", ["agent", "desktop-core", "server", "shared"]),
  lockfile("desktop/Cargo.lock", ["assimilate-desktop", "desktop-core", "shared"]),
  { path: "frontend/package.json", patterns: [/^( {2}"version": ")([^"]+)(")/m] },
  {
    path: "frontend/package-lock.json",
    patterns: [/^( {2}"version": ")([^"]+)(")/m, /^( {4}"": \{\n(?: {6}.*\n)*? {6}"version": ")([^"]+)(")/m],
  },
]);

/** The versions `text` carries at `patterns`. Throws if one is not there. */
function readVersions({ path, patterns }, text) {
  return patterns.map((pattern) => {
    const match = pattern.exec(text);
    if (!match) throw new Error(`${path}: no version found for ${pattern}`);
    return match[2];
  });
}

/** `text` with `version` at each of `patterns`. */
function writeVersions({ patterns }, text, version) {
  return patterns.reduce(
    (current, pattern) =>
      current.replace(pattern, (_, before, _old, after) => `${before}${version}${after}`),
    text,
  );
}

module.exports = {
  VERSION_FILES,
  compareVersions,
  newestRelease,
  parseReleaseVersion,
  parseVersion,
  readVersions,
  versionOfTag,
  writeVersions,
};
