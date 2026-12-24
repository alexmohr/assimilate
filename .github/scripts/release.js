// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Prepares and checks a version release; see docs/contributing/releasing.md.
// Run it from the root of the repository. It never publishes anything.
//
// Usage: node .github/scripts/release.js prepare <version>
//          Writes the version into every file that carries it, and the changes
//          since the last release into CHANGELOG.md.
//        node .github/scripts/release.js check <tag>
//          Fails unless the checked-out commit may be released as <tag>. In a
//          workflow, sets the outputs of the "Check the tag" job.
//        node .github/scripts/release.js notes <version>
//          Prints what CHANGELOG.md says about the version.

const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const {
  MAX_SECTION_LENGTH,
  extractSection,
  groupTitles,
  insertSection,
  renderSection,
} = require("./lib/changelog.js");
const {
  VERSION_FILES,
  compareVersions,
  newestRelease,
  parseReleaseVersion,
  readVersions,
  versionOfTag,
  writeVersions,
} = require("./lib/release-version.js");

const CHANGELOG = "CHANGELOG.md";
const MAIN = "refs/remotes/origin/main";

function git(...args) {
  return execFileSync("git", args, { encoding: "utf-8", maxBuffer: 64 * 1024 * 1024 });
}

function lines(text) {
  return text.split("\n").filter(Boolean);
}

/** The one version all files carry. Throws if they disagree. */
function currentVersion() {
  const versions = new Set(
    VERSION_FILES.flatMap((file) => readVersions(file, fs.readFileSync(file.path, "utf-8"))),
  );
  if (versions.size !== 1) {
    throw new Error(`the files carry different versions: ${[...versions].join(", ")}`);
  }
  return [...versions][0];
}

function prepare(version, { today = new Date() } = {}) {
  parseReleaseVersion(version);
  if (lines(git("rev-parse", "--is-shallow-repository"))[0] !== "false") {
    throw new Error("this clone lacks older commits: run git fetch --unshallow --tags first");
  }
  const current = currentVersion();
  // The nightlies are numbered after the version in the files, so a release
  // that did not raise it would be older than the nightlies before it.
  if (compareVersions(version, current) <= 0) {
    throw new Error(`${version} is not newer than ${current}, the version in the files`);
  }
  const last = newestRelease(lines(git("tag", "--list", "v*", "--merged", "HEAD")));
  const first = last === null;
  const range = first ? "HEAD" : `v${last}..HEAD`;
  const titles = lines(git("log", "--no-merges", "--format=%s", range));
  const { groups, unsorted } = groupTitles(titles, { first });
  const date = today.toISOString().slice(0, 10);
  const section = renderSection({ version, date, groups, first });

  const changelog = fs.readFileSync(CHANGELOG, "utf-8");
  fs.writeFileSync(CHANGELOG, insertSection(changelog, section));
  for (const file of VERSION_FILES) {
    const text = fs.readFileSync(file.path, "utf-8");
    fs.writeFileSync(file.path, writeVersions(file, text, version));
  }

  console.log(`${CHANGELOG} and the version files are ready for ${version}. Review them.`);
  if (unsorted.length > 0) {
    console.log(`\nNot in ${CHANGELOG}, because the title is no conventional commit:`);
    for (const title of unsorted) console.log(`  ${title}`);
  }
}

/** The image tags of a release, as docker/metadata-action rules. */
function imageTags(version, latest) {
  const [major, minor] = parseReleaseVersion(version);
  const tags = [version];
  // Re-running the workflow of an older release must not move these back.
  if (latest) {
    tags.push(`${major}.${minor}`);
    // 0.x releases may break compatibility, so no tag spans them.
    if (major > 0) tags.push(`${major}`);
    tags.push("latest");
  }
  return tags.map((tag) => `type=raw,value=${tag}`);
}

function isOnMain() {
  try {
    git("merge-base", "--is-ancestor", "HEAD", MAIN);
    return true;
  } catch (e) {
    // 1 is git's "no"; anything else is an error of its own.
    if (e.status === 1) return false;
    throw e;
  }
}

function check(tag) {
  const version = versionOfTag(tag);
  if (!isOnMain()) throw new Error(`${tag}: this commit is not on main`);
  const current = currentVersion();
  if (current !== version) {
    throw new Error(`${tag}: the files of this commit carry version ${current}`);
  }
  readNotes(version);
  const newest = newestRelease(lines(git("tag", "--list", "v*")));
  const latest = newest === null || compareVersions(version, newest) >= 0;
  if (process.env.GITHUB_OUTPUT) {
    fs.appendFileSync(
      process.env.GITHUB_OUTPUT,
      [
        `version=${version}`,
        `latest=${latest}`,
        "image-tags<<END_OF_TAGS",
        ...imageTags(version, latest),
        "END_OF_TAGS",
        "",
      ].join("\n"),
    );
  }
  console.log(`${tag} can be released${latest ? " as the latest version" : ""}.`);
}

function readNotes(version) {
  parseReleaseVersion(version);
  const section = extractSection(fs.readFileSync(CHANGELOG, "utf-8"), version);
  if (!section) throw new Error(`${CHANGELOG} says nothing about ${version}`);
  if (section.length > MAX_SECTION_LENGTH) {
    throw new Error(`${CHANGELOG}: the section of ${version} is too long for release notes`);
  }
  return section;
}

const COMMANDS = new Map([
  ["prepare", (version) => prepare(version)],
  ["check", check],
  ["notes", (version) => console.log(readNotes(version))],
]);

function main([name, argument, ...rest]) {
  const command = COMMANDS.get(name);
  if (!command || !argument || rest.length > 0) {
    console.error("usage: release.js prepare <version> | check <tag> | notes <version>");
    return 2;
  }
  try {
    command(argument);
    return 0;
  } catch (e) {
    console.error(`release.js: ${e.message}`);
    return 1;
  }
}

module.exports = { imageTags, main, prepare };

if (require.main === module) process.exitCode = main(process.argv.slice(2));
