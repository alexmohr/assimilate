// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides which of ci.yml's macOS, Windows and desktop installer jobs a pull
// request needs. GitHub runs few of those jobs at a time, so a pull request
// starts them only when it changes a file they depend on. Every push to
// `main` starts all of them.

const PULL_REQUEST_EVENT = "pull_request";

/** GitHub lists at most this many files of a pull request. */
const MAX_LISTED_FILES = 3000;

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
  // The macOS checks and the macOS and Windows agent packages.
  // The script is the repository host the Windows agent is tested against.
  agent: [
    ...BUILD_INPUTS,
    ...AGENT_SOURCES,
    ...BUNDLE_INPUTS,
    /^scripts\/wsl-borg-host\.sh$/,
  ],
  // The Windows checks, which lint every crate, the server included.
  windows: [...BUILD_INPUTS, /^crates\//, /^\.sqlx\//, /^testdata\//],
  // The installers. They also contain the server, the agent and the web UI,
  // but those are built and tested by jobs of their own.
  desktop: [
    ...BUILD_INPUTS,
    ...BUNDLE_INPUTS,
    /^crates\/desktop-core\//,
    /^desktop\//,
    /^packaging\/arch\//,
    /^scripts\/(arch_pkgbuild|glibc_floor)\.py$/,
    /^scripts\/(build-libxml2|test-desktop-package|with-unlocked-keyring)\.sh$/,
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
    const entries = await github.paginate(github.rest.pulls.listFiles, {
      ...context.repo,
      pull_number: context.payload.pull_request.number,
      per_page: 100,
    });
    // A longer list is cut off, so a file that matters could be missing.
    if (entries.length < MAX_LISTED_FILES) {
      // A moved file counts at its old place too.
      selected = selectJobs(
        entries.flatMap((entry) => [entry.filename, entry.previous_filename].filter(Boolean)),
      );
    }
  }
  for (const [group, wanted] of Object.entries(selected)) {
    core.info(`${group}: ${wanted}`);
    core.setOutput(group, wanted);
  }
}

module.exports = { selectJobs, main, MAX_LISTED_FILES };
