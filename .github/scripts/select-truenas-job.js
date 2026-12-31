// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Decides whether a pull request needs ci.yml's test on a real TrueNAS system.
// It downloads and installs one, so it runs only when a file it depends on
// changes, and on every push to `main`.

const { changedFiles, fileNames } = require("./lib/changed-files.js");

const PULL_REQUEST_EVENT = "pull_request";

// The apps, the pages the test follows, and what the server does on a
// repository host and its storage.
const INPUTS = [
  /^\.github\/actions\/(setup-vm-test|stage-agent-binaries)\//,
  /^\.github\/scripts\/select-truenas-job\.js$/,
  /^\.github\/workflows\/ci\.yml$/,
  /^Dockerfile\.(agent|server)$/,
  /^contrib\/truenas\//,
  /^crates\/server\/src\/(api\/append_only|maintenance)(\.rs$|\/)/,
  // Of the SSH code: the keys the test sets up, the host keys it confirms,
  // append-only and the snapshots. It deploys no agent over SSH.
  /^crates\/server\/src\/ssh\/(append_only|authorized_keys|backup_key|host_keys|keys|snapshot|ssh2_keys)\.rs$/,
  /^docker-entrypoint\.sh$/,
  /^docs\/(append-only|truenas)\.md$/,
  /^frontend\/src\/components\/RepoMaintenanceSnapshot\.vue$/,
  /^scripts\/test-truenas\.sh$/,
  /^scripts\/truenas\//,
];

/** The unit tests of the server, which are in none of its images. */
const UNIT_TESTS = /^crates\/.*(\/tests\/|tests\.rs$)/;

/** Whether a change to `files` needs the test. */
function needsTrueNas(files) {
  return files.some(
    (file) => !UNIT_TESTS.test(file) && INPUTS.some((input) => input.test(file)),
  );
}

async function main({ github, context, core }) {
  let wanted = true;
  if (context.eventName === PULL_REQUEST_EVENT) {
    // Nothing is known when the list of files is cut off.
    const entries = await changedFiles({ github, context });
    if (entries) wanted = needsTrueNas(entries.flatMap(fileNames));
  }
  core.info(`truenas: ${wanted}`);
  core.setOutput("truenas", wanted);
}

module.exports = { main, needsTrueNas };
