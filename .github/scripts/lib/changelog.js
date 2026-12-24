// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Turns conventional commit titles into the sections of CHANGELOG.md. The
// release notes on GitHub are the same section, read back from the file.

/** `type(scope)!: subject`, the title a commit needs to be listed. */
const CONVENTIONAL_TITLE = /^([a-z]+)(?:\(([^()]+)\))?(!)?: +(\S.*)$/;

const BREAKING_HEADING = "Breaking changes";

/** The commit types a user of a release cares about, in the order listed. */
const TYPE_HEADINGS = Object.freeze({ feat: "Features", fix: "Fixes", perf: "Performance" });

/** Parts of the repository that are in no release. */
const INTERNAL_SCOPES = new Set([
  "ci",
  "demo",
  "e2e",
  "harness",
  "jscpd",
  "lint",
  "lints",
  "opencode-harness",
  "review",
  "screenshots",
  "scripts",
  "site",
  "skills",
  "test",
  "tests",
  "website",
]);

/** GitHub refuses release notes of more than 125000 characters. */
const MAX_SECTION_LENGTH = 120_000;

/** A commit title as `{ type, scope, breaking, subject }`, or null. */
function parseTitle(title) {
  const match = CONVENTIONAL_TITLE.exec(title.trim());
  if (!match) return null;
  const [, type, scope = null, bang, subject] = match;
  return { type, scope, breaking: bang !== undefined, subject };
}

/**
 * Text from a commit title, safe to put into Markdown: nothing in it becomes
 * a link, HTML or emphasis, and an @name notifies nobody. Code spans stay.
 */
function escapeMarkdown(text) {
  return text
    .split(/(`[^`]+`)/)
    .map((part, index) =>
      index % 2 === 1
        ? part
        : part
            .replace(/[\\`*[\]<>&]|(?<![A-Za-z0-9])_|_(?![A-Za-z0-9])/g, "\\$&")
            .replace(/@[A-Za-z0-9][A-Za-z0-9/-]*/g, "`$&`"),
    )
    .join("");
}

function entry({ scope, subject }) {
  const text = escapeMarkdown(subject);
  const sentence = text.charAt(0).toUpperCase() + text.slice(1);
  return scope ? `- **${escapeMarkdown(scope)}:** ${sentence}` : `- ${sentence}`;
}

/**
 * The entries of `titles` (newest first) by heading, and the titles that are
 * no conventional commits, which nobody can sort by machine. With `first`,
 * only the features count: nobody had a release that a fix or a breaking
 * change could matter to.
 */
function groupTitles(titles, { first }) {
  const headings = first
    ? [TYPE_HEADINGS.feat]
    : [BREAKING_HEADING, ...Object.values(TYPE_HEADINGS)];
  const groups = new Map(headings.map((heading) => [heading, new Set()]));
  const unsorted = [];
  for (const title of titles) {
    const commit = parseTitle(title);
    if (!commit) {
      unsorted.push(title);
      continue;
    }
    if (INTERNAL_SCOPES.has(commit.scope)) continue;
    const heading =
      commit.breaking && !first
        ? BREAKING_HEADING
        : Object.hasOwn(TYPE_HEADINGS, commit.type)
          ? TYPE_HEADINGS[commit.type]
          : null;
    groups.get(heading)?.add(entry(commit));
  }
  return { groups, unsorted };
}

/** The CHANGELOG.md section of `version`, without a trailing newline. */
function renderSection({ version, date, groups, first }) {
  const blocks = [`## ${version} (${date})`];
  if (first) {
    blocks.push(
      "The first version release. It lists every feature; what was fixed before it is left out.",
    );
  }
  for (const [heading, entries] of groups) {
    if (entries.size > 0) blocks.push(`### ${heading}`, [...entries].join("\n"));
  }
  if (blocks.length === 1) blocks.push("No changes that a user would notice.");
  return blocks.join("\n\n");
}

/** `changelog` with `section` put above the newest one. */
function insertSection(changelog, section) {
  const newest = changelog.search(/^## /m);
  const head = newest === -1 ? changelog : changelog.slice(0, newest);
  const rest = newest === -1 ? "" : `\n${changelog.slice(newest)}`;
  return `${head.trimEnd()}\n\n${section}\n${rest}`;
}

/** What the section of `version` says below its heading, or null. */
function extractSection(changelog, version) {
  for (const part of changelog.split(/^## /m).slice(1)) {
    const [heading, ...body] = part.split("\n");
    if (heading.split(" ")[0] === version) return body.join("\n").trim();
  }
  return null;
}

module.exports = {
  MAX_SECTION_LENGTH,
  escapeMarkdown,
  extractSection,
  groupTitles,
  insertSection,
  parseTitle,
  renderSection,
};
