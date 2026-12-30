// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/**
 * Runs the `main` of a script that selects jobs for an event with these changed
 * files. Returns the outputs it `set`, and what it `requested` from GitHub.
 */
async function selectOutputs(main, eventName, files) {
  const set = {};
  let requested = null;
  await main({
    github: {
      paginate: async (_fn, params) => {
        requested = params;
        return files;
      },
      rest: { pulls: { listFiles: () => {} } },
    },
    context: {
      eventName,
      repo: { owner: "o", repo: "r" },
      payload: { pull_request: { number: 7 } },
    },
    core: {
      info: () => {},
      setOutput: (name, value) => {
        set[name] = value;
      },
    },
  });
  return { set, requested };
}

module.exports = { selectOutputs };
