// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const { setTimeout: sleep } = require("node:timers/promises");

/**
 * Tries `attempt` until it returns something, and returns that. Fails after
 * `seconds`, naming `what` was waited for and the last error.
 */
async function until(what, seconds, attempt, { pause = 2000 } = {}) {
  const deadline = Date.now() + seconds * 1000;
  let last;
  do {
    try {
      const result = await attempt();
      if (result) return result;
      last = undefined;
    } catch (error) {
      last = error;
    }
    await sleep(pause);
  } while (Date.now() < deadline);
  throw new Error(`waited ${seconds} seconds, but not: ${what}`, { cause: last });
}

module.exports = { until };
