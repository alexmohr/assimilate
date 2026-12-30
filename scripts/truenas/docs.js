// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Takes the commands a page of the documentation tells the reader to run, so
// the test follows the page and fails when the page is wrong.

const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..", "..");

/** The code blocks of a page, without the indentation of a list around them. */
function codeBlocks(markdown) {
  return [...markdown.matchAll(/^( *)```\w*\n(.*?)^\1```$/gms)].map(([, indent, code]) =>
    code
      .split("\n")
      .map((line) => (line.startsWith(indent) ? line.slice(indent.length) : line))
      .join("\n"),
  );
}

/** The only code block of `page` that has `marker` in it. */
function codeBlock(page, marker) {
  const found = codeBlocks(readFileSync(join(ROOT, page), "utf-8")).filter((code) =>
    code.includes(marker),
  );
  if (found.length !== 1) {
    throw new Error(`${page} has ${found.length} code blocks with ${marker}, not one`);
  }
  return found[0];
}

/** `code` with every placeholder of `values` filled in, and none left over. */
function filledIn(code, values) {
  let text = code;
  for (const [placeholder, value] of Object.entries(values)) {
    if (!text.includes(placeholder)) throw new Error(`no ${placeholder} in:\n${code}`);
    text = text.replaceAll(placeholder, value);
  }
  const left = text.match(/<[a-z][^<>\n]*>/i);
  if (left) throw new Error(`${left[0]} is not filled in`);
  return text;
}

module.exports = { ROOT, codeBlock, codeBlocks, filledIn };
