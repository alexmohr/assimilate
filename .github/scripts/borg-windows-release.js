// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Opens an issue when marcpope/borg-windows has another latest release than the
// one desktop/bundle.toml pins, which Dependabot cannot see:
// - a release that was not reported yet opens an issue, or moves the open one on;
// - one whose issue a maintainer closed is not reported again;
// - once the pin is the latest release, the open issue is closed.
// Nobody is assigned or mentioned. Run weekly by borg-windows-release.yml.

const fs = require("node:fs");

const { ensureLabelExists } = require("./lib/labels");

const UPSTREAM = { owner: "marcpope", repo: "borg-windows" };
const ASSET = "borg-windows.zip";
const LABEL = {
  name: "borg-windows",
  color: "0e8a16",
  description: "A new borg-windows release — opened and closed by borg-windows-release.yml.",
};
const EXTRA_LABELS = ["dependencies"];

const PINNED_TAG = /\/marcpope\/borg-windows\/releases\/download\/([^/"]+)\/borg-windows\.zip"/;
// The tag and the digest are written by others and end up in an issue.
const TAG = /^[\w.+-]{1,60}$/;
const SHA256 = /^sha256:([0-9a-f]{64})$/;
// Kept in the issue: the release it is about.
const MARKER = /<!-- borg-windows-release="([^"]*)" -->/;

function issueTitle(tag) {
  return `Update borg-windows to ${tag}`;
}

function issueBody(pinned, { tag, sha256 }) {
  const repo = `https://github.com/${UPSTREAM.owner}/${UPSTREAM.repo}`;
  return [
    `[${tag}](${repo}/releases/tag/${tag}) is the latest release of borg-windows. The Windows agent and`,
    `the Windows desktop app ship ${pinned}.`,
    "",
    `1. Read [what changed since ${pinned}](${repo}/compare/${pinned}...${tag}). The build carries no`,
    "   attestation, so this review and the digest are all that vouches for it.",
    "2. In `desktop/bundle.toml`, change `name`, `url` and `sha256` under",
    "   `[borg.assets.x86_64-pc-windows-msvc]`, and the release in the comment above it if it is named there.",
    sha256
      ? `   GitHub lists this SHA-256 for \`${ASSET}\`: \`${sha256}\`.`
      : `   GitHub lists no SHA-256 for \`${ASSET}\`, so compute it from the download.`,
    "3. Update `scripts/tests/test_desktop_bundle.py`, which names the release too.",
    "",
    "This issue is closed once the pin has moved. Close it yourself to skip this release.",
    "",
    `<!-- borg-windows-release="${tag}" -->`,
  ].join("\n");
}

function pinnedTag(bundle) {
  const tag = bundle.match(PINNED_TAG)?.[1];
  if (!tag) throw new Error("desktop/bundle.toml pins no borg-windows release");
  return tag;
}

async function latestRelease(github) {
  const { data } = await github.rest.repos.getLatestRelease(UPSTREAM);
  if (!TAG.test(data.tag_name)) {
    throw new Error(`borg-windows has an unexpected tag: ${JSON.stringify(data.tag_name)}`);
  }
  const asset = data.assets.find(({ name }) => name === ASSET);
  return { tag: data.tag_name, sha256: asset?.digest?.match(SHA256)?.[1] };
}

/** The issues this script opened, as [{ issue, tag }]. */
async function reportedReleases(github, target) {
  const issues = await github.paginate(github.rest.issues.listForRepo, {
    ...target,
    labels: LABEL.name,
    state: "all",
    per_page: 100,
  });
  return issues
    .filter((issue) => !issue.pull_request)
    .map((issue) => ({ issue, tag: issue.body?.match(MARKER)?.[1] }))
    .filter(({ tag }) => tag);
}

async function main({ github, context, core, bundlePath }) {
  const pinned = pinnedTag(fs.readFileSync(bundlePath, "utf-8"));
  const latest = await latestRelease(github);
  const target = { owner: context.repo.owner, repo: context.repo.repo };
  await ensureLabelExists(github, target.owner, target.repo, LABEL);
  const reported = await reportedReleases(github, target);
  const open = reported.find(({ issue }) => issue.state === "open");

  if (latest.tag === pinned) {
    if (open) {
      const { number } = open.issue;
      await github.rest.issues.createComment({
        ...target,
        issue_number: number,
        body: `Closing: \`desktop/bundle.toml\` pins ${pinned}, the latest release.`,
      });
      await github.rest.issues.update({ ...target, issue_number: number, state: "closed" });
    }
    core.info(`${pinned} is pinned and is the latest release.`);
    return;
  }
  if (reported.some(({ tag }) => tag === latest.tag)) {
    core.info(`${latest.tag} was reported before.`);
    return;
  }
  const text = { title: issueTitle(latest.tag), body: issueBody(pinned, latest) };
  if (open) {
    await github.rest.issues.update({ ...target, issue_number: open.issue.number, ...text });
  } else {
    await github.rest.issues.create({ ...target, ...text, labels: [LABEL.name, ...EXTRA_LABELS] });
  }
  core.info(`Reported ${latest.tag}; ${pinned} is pinned.`);
}

module.exports = { main, pinnedTag, LABEL };
