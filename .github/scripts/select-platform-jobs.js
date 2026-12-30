// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides which of ci.yml's Windows, agent package and desktop installer jobs a
// pull request needs; select-macos-jobs.js decides on the macOS ones. GitHub runs few of those jobs at a time, so a pull request
// starts them only when it changes a file they depend on. Every push to
// `main` starts all of them.

const PULL_REQUEST_EVENT = "pull_request";

const { changedFiles, fileNames, MAX_LISTED_FILES } = require("./lib/changed-files.js");

// What every build here depends on: the Rust dependencies and the workflows.
const BUILD_INPUTS = [
  /^Cargo\.(toml|lock)$/,
  /^clippy\.toml$/,
  /^\.cargo\//,
  /^\.github\/actions\//,
  /^\.github\/workflows\/(ci|build-agent|build-desktop)\.yml$/,
  /^\.github\/scripts\/select-platform-jobs\.js$/,
];

const AGENT_SOURCES = [/^crates\/(agent|shared)\//, /^testdata\//];

// The script that packages borg, the versions it downloads, and the third-party
// notices of our binaries.
const BUNDLE_INPUTS = [
  /^desktop\/bundle\.toml$/,
  /^scripts\/(desktop_bundle|rust_notices)\.py$/,
  /^scripts\/rust-license-texts\.toml$/,
];

/** The files each group of jobs depends on, by the name of its job output. */
const JOB_INPUTS = Object.freeze({
  // The Windows agent package.
  // The script is the repository host the Windows agent is tested against.
  agent: [
    ...BUILD_INPUTS,
    ...AGENT_SOURCES,
    ...BUNDLE_INPUTS,
    /^scripts\/wsl-borg-host\.sh$/,
  ],
  // The Windows checks, which lint every crate, the server included.
  windows: [
    ...BUILD_INPUTS,
    /^crates\//,
    /^\.sqlx\//,
    /^testdata\//,
    /^scripts\/test-install-ps1\.ps1$/,
  ],
  // The installers. They also contain the server, the agent and the web UI,
  // but those are built and tested by jobs of their own.
  desktop: [
    ...BUILD_INPUTS,
    ...BUNDLE_INPUTS,
    /^crates\/desktop-core\//,
    /^desktop\//,
    /^Dockerfile\.desktop$/,
    /^packaging\/(arch|docker|flatpak)\//,
    /^scripts\/(arch_pkgbuild|glibc_floor)\.py$/,
    /^scripts\/(build-flatpak|build-libxml2|with-unlocked-keyring)\.sh$/,
    /^scripts\/test-desktop-(package|sandbox)\.sh$/,
  ],
});

/** Which groups the changed `files` need, as `{ agent, windows, desktop }`. */
function selectJobs(files) {
  return Object.fromEntries(
    Object.entries(JOB_INPUTS).map(([group, inputs]) => [
      group,
      files.some((file) => inputs.some((input) => input.test(file))),
    ]),
  );
}

function allJobs() {
  return Object.fromEntries(Object.keys(JOB_INPUTS).map((group) => [group, true]));
}

async function main({ github, context, core }) {
  let selected = allJobs();
  if (context.eventName === PULL_REQUEST_EVENT) {
    const entries = await changedFiles({ github, context });
    if (entries) selected = selectJobs(entries.flatMap(fileNames));
  }
  for (const [group, wanted] of Object.entries(selected)) {
    core.info(`${group}: ${wanted}`);
    core.setOutput(group, wanted);
  }
}

module.exports = { selectJobs, main, BUNDLE_INPUTS, MAX_LISTED_FILES };
