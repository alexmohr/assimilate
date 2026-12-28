// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides which of ci.yml's macOS jobs a pull request starts. GitHub often has
// no macOS runner for hours, and a pull request that waits for one can't be
// merged. So only a change to the macOS packages or to code that exists for
// macOS starts them, or the label below. Every push to `main` starts all of
// them, and macos-failure-issues.js opens an issue when one fails there.

const { PULL_REQUEST_EVENT } = require("./lib/coverage-need.js");
const { changedFiles, fileNames } = require("./lib/changed-files.js");
const { BUNDLE_INPUTS } = require("./select-platform-jobs.js");

/** Starts every macOS job on a pull request that has it. */
const LABEL = "macos builds";

/**
 * Per job output: `files` are the files of the macOS packages, and `code` is
 * the code of which only a change that mentions macOS counts.
 */
const JOB_INPUTS = Object.freeze({
  // The macOS checks of the agent and its two packages.
  "macos-agent": {
    files: [
      ...BUNDLE_INPUTS,
      /^\.github\/workflows\/build-agent\.yml$/,
      /^\.github\/actions\/setup-agent-package-build\//,
      /^crates\/agent\/src\/(launchd|launchd_plist|service_config)\.rs$/,
    ],
    code: /^crates\/(agent|shared)\/.*\.(rs|toml)$/,
  },
  // The two desktop installers for macOS.
  "macos-desktop": {
    files: [
      ...BUNDLE_INPUTS,
      /^\.github\/workflows\/build-desktop\.yml$/,
      /^desktop\/(tauri[^/]*\.json|build\.rs|icons\/.*)$/,
    ],
    code: /^(crates\/desktop-core|desktop)\/.*\.(rs|toml)$/,
  },
});

const MENTIONS_MACOS = /macos|darwin|launchd|apple/i;

/** Which macOS jobs the changed files `entries` need, by job output. */
function selectMacosJobs(entries) {
  return Object.fromEntries(
    Object.entries(JOB_INPUTS).map(([job, { files, code }]) => [
      job,
      entries.some((entry) =>
        fileNames(entry).some(
          (name) =>
            files.some((file) => file.test(name)) ||
            // The patch also has the lines around a change, so a change
            // inside a short block for macOS counts.
            (code.test(name) && MENTIONS_MACOS.test(entry.patch ?? "")),
        ),
      ),
    ]),
  );
}

/** Asks GitHub: the event a re-run gets still has the labels of the first run. */
async function hasLabel({ github, context }) {
  const { data } = await github.rest.pulls.get({
    ...context.repo,
    pull_number: context.payload.pull_request.number,
  });
  return data.labels.some((label) => label.name === LABEL);
}

async function main({ github, context, core }) {
  let selected = Object.fromEntries(Object.keys(JOB_INPUTS).map((job) => [job, true]));
  if (context.eventName === PULL_REQUEST_EVENT && !(await hasLabel({ github, context }))) {
    const entries = await changedFiles({ github, context });
    if (entries) selected = selectMacosJobs(entries);
  }
  for (const [job, wanted] of Object.entries(selected)) {
    core.info(`${job}: ${wanted}`);
    core.setOutput(job, wanted);
  }
}

module.exports = { selectMacosJobs, main, LABEL };
