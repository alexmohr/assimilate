// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/** GitHub lists at most this many files of a pull request. */
const MAX_LISTED_FILES = 3000;

/**
 * The files the pull request of `context` changes, as GitHub lists them, or
 * null when the list is cut off, so that a file that matters could be missing.
 */
async function changedFiles({ github, context }) {
  const entries = await github.paginate(github.rest.pulls.listFiles, {
    ...context.repo,
    pull_number: context.payload.pull_request.number,
    per_page: 100,
  });
  return entries.length < MAX_LISTED_FILES ? entries : null;
}

/** The names of a changed file. A moved one counts at its old place too. */
function fileNames(entry) {
  return [entry.filename, entry.previous_filename].filter(Boolean);
}

module.exports = { changedFiles, fileNames, MAX_LISTED_FILES };
