// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Keeps one GitHub issue per security advisory that `cargo deny` reports, so a
// new advisory shows up without waiting for the next CI run. Per advisory:
// - newly reported: an issue labelled `advisory` is opened;
// - still reported: the issue gets a reminder after REMINDER_INTERVAL_DAYS
//   without activity, and is reopened if it was closed;
// - no longer reported: the issue is closed.
// Nobody is assigned or mentioned. Run daily by advisories.yml.

const fs = require("node:fs");

const LABEL = {
  name: "advisory",
  color: "f75c39",
  description: "Security advisory reported by cargo-deny — opened and closed by advisories.yml.",
};
const EXTRA_LABELS = ["dependencies"];
// Only issues titled with such an ID are managed; anything else someone files
// under the label is left alone.
const ADVISORY_ID = /^RUSTSEC-\d{4}-\d{4}\b/;
const REMINDER_INTERVAL_DAYS = 7;
const MAX_PATHS = 10;
const MAX_DESCRIPTION_LENGTH = 40_000;
const DAY_MS = 24 * 60 * 60 * 1000;

/** The chains from a crate up to the workspace members that pull it in. */
function dependencyPaths(node, suffix = [], paths = []) {
  if (paths.length >= MAX_PATHS) return paths;
  const { name, version, kind } = node.Krate;
  const chain = [...suffix, `${name} ${version}${kind ? ` (${kind})` : ""}`];
  if (!node.parents || node.parents.length === 0 || node.repeat) {
    paths.push(chain.join(" <- "));
    return paths;
  }
  for (const parent of node.parents) dependencyPaths(parent, chain, paths);
  return paths;
}

function parseLine(line) {
  try {
    return JSON.parse(line);
  } catch {
    return null; // cargo's own progress output shares the stream
  }
}

/**
 * Merge the JSON-lines reports, [{ lockfile, text }], into one entry per
 * advisory. `incomplete` lists the lockfiles whose report has no summary line,
 * i.e. cargo-deny died before it finished: such a report says nothing about
 * which advisories are gone. `other` holds diagnostics that are not
 * advisories, such as a yanked crate.
 */
function parseReports(reports) {
  const advisories = new Map();
  const other = [];
  const incomplete = [];
  for (const { lockfile, text } of reports) {
    const entries = text.split("\n").map(parseLine).filter(Boolean);
    if (!entries.some((entry) => entry.type === "summary")) incomplete.push(lockfile);
    for (const { type, fields } of entries) {
      if (type !== "diagnostic") continue;
      const { advisory } = fields;
      if (!advisory) {
        other.push({ lockfile, ...fields });
        continue;
      }
      const solution = (fields.notes || []).find((note) => note.startsWith("Solution: "));
      const item = advisories.get(advisory.id) ?? {
        advisory,
        kind: fields.code,
        solution: solution?.slice("Solution: ".length),
        found: new Set(),
        paths: new Set(),
      };
      advisories.set(advisory.id, item);
      for (const graph of fields.graphs || []) {
        item.found.add(`\`${graph.Krate.version}\` in \`${lockfile}\``);
        for (const path of dependencyPaths(graph)) {
          if (item.paths.size < MAX_PATHS) item.paths.add(path);
        }
      }
    }
  }
  return { advisories, other, incomplete };
}

// Advisory texts are written by others and can name GitHub accounts. A
// zero-width space after the @ keeps the issue from notifying them.
function withoutMentions(text) {
  return text.replace(/@(?=\w)/g, "@\u200b");
}

function issueTitle({ advisory }) {
  return withoutMentions(`${advisory.id} (${advisory.package}): ${advisory.title}`);
}

function issueBody({ advisory, kind, solution, found, paths }, workflowUrl) {
  const rows = [
    ["Advisory", `[${advisory.id}](https://rustsec.org/advisories/${advisory.id})`],
    ["Kind", kind],
    ["Crate", `\`${advisory.package}\``],
    ["Found", [...found].join(", ")],
    ["Date", advisory.date],
    ["CVSS", advisory.cvss],
    ["Aliases", (advisory.aliases || []).join(", ")],
    ["Details", advisory.url],
    ["Solution", solution],
  ].filter(([, value]) => value);
  let description = advisory.description || "_No description._";
  if (description.length > MAX_DESCRIPTION_LENGTH) {
    description = `${description.slice(0, MAX_DESCRIPTION_LENGTH)}\n\n_(truncated)_`;
  }
  return withoutMentions(
    [
      `\`cargo deny check advisories\` reports **${advisory.id}**: ${advisory.title}`,
      "",
      "| | |",
      "| --- | --- |",
      ...rows.map(([key, value]) => `| ${key} | ${String(value).replace(/\|/g, "\\|")} |`),
      "",
      "### Dependency paths",
      "",
      "```text",
      ...paths,
      "```",
      "",
      "<details><summary>Advisory description</summary>",
      "",
      description,
      "",
      "</details>",
      "",
      "### How to resolve",
      "",
      "Update or replace the affected dependency until `cargo deny check advisories` passes. If the",
      "advisory does not affect Assimilate, a maintainer can accept it by adding its ID and a reason",
      "to `ignore` in the `deny.toml` next to that `Cargo.lock`.",
      "",
      `The [advisory check](${workflowUrl}) runs daily. While the advisory is reported, it posts a`,
      `reminder after ${REMINDER_INTERVAL_DAYS} days without activity and reopens this issue if it was closed.`,
      "Once the advisory is no longer reported, it closes the issue.",
    ].join("\n"),
  );
}

async function ensureLabel(github, owner, repo) {
  try {
    await github.rest.issues.createLabel({ owner, repo, ...LABEL });
  } catch (err) {
    if (err.status !== 422) throw err; // 422 = label already exists
  }
}

/** The issue of each advisory ID: the open one if any, otherwise the newest. */
async function existingIssues(github, owner, repo) {
  const issues = await github.paginate(github.rest.issues.listForRepo, {
    owner,
    repo,
    labels: LABEL.name,
    state: "all",
    per_page: 100,
  });
  const byId = new Map();
  const oldestFirst = issues.filter((i) => !i.pull_request).sort((a, b) => a.number - b.number);
  for (const issue of oldestFirst) {
    const id = issue.title.match(ADVISORY_ID)?.[0];
    if (id && (isOpen(issue) || !isOpen(byId.get(id)))) byId.set(id, issue);
  }
  return byId;
}

function isOpen(issue) {
  return issue?.state === "open";
}

function normalize(text) {
  return (text || "").replace(/\r\n/g, "\n").trim();
}

/** Bring the issue of a reported advisory up to date; returns what was done. */
async function syncReported({ github, owner, repo, runUrl, workflowUrl }, item, issue) {
  const title = issueTitle(item);
  const body = issueBody(item, workflowUrl);
  if (!issue) {
    const { data } = await github.rest.issues.create({
      owner,
      repo,
      title,
      body,
      labels: [LABEL.name, ...EXTRA_LABELS],
    });
    return { number: data.number, action: "opened" };
  }

  // Every write counts as activity on the issue and would push the reminder
  // back, so it is only touched when something is different.
  const target = { owner, repo, issue_number: issue.number };
  const reopen = !isOpen(issue);
  const changed = issue.title !== title || normalize(issue.body) !== normalize(body);
  const idleDays = Math.floor((Date.now() - Date.parse(issue.updated_at)) / DAY_MS);
  const remind = !reopen && idleDays >= REMINDER_INTERVAL_DAYS;
  if (reopen || changed) {
    await github.rest.issues.update({
      ...target,
      title,
      body,
      ...(reopen ? { state: "open", state_reason: "reopened" } : {}),
    });
  }
  if (reopen || remind) {
    const message = reopen
      ? "Reopened: the advisory is still reported. A maintainer can accept it in `deny.toml`."
      : `Reminder: the advisory is still reported, and this issue had no activity for ${idleDays} days.`;
    await github.rest.issues.createComment({ ...target, body: `${message}\n\n[Check run](${runUrl})` });
  }
  const action = reopen ? "reopened" : remind ? "reminded" : changed ? "updated" : "unchanged";
  return { number: issue.number, action };
}

async function closeResolved({ github, owner, repo, runUrl }, issue) {
  const target = { owner, repo, issue_number: issue.number };
  await github.rest.issues.createComment({
    ...target,
    body:
      "Closing: the advisory is no longer reported. The dependency was updated or removed, or the " +
      `advisory was accepted in \`deny.toml\`.\n\n[Check run](${runUrl})`,
  });
  await github.rest.issues.update({ ...target, state: "closed", state_reason: "completed" });
}

/** `reports` is [{ lockfile, path }], one cargo-deny JSON report per lockfile. */
async function syncAdvisoryIssues({ github, context, core, reports }) {
  const { advisories, other, incomplete } = parseReports(
    reports.map(({ lockfile, path }) => ({ lockfile, text: fs.readFileSync(path, "utf-8") })),
  );
  if (incomplete.length > 0) {
    core.setFailed(`cargo-deny did not finish for ${incomplete.join(", ")}; no issue was changed.`);
    return;
  }

  const { owner, repo } = context.repo;
  const actionsUrl = `${context.serverUrl}/${owner}/${repo}/actions`;
  const target = {
    github,
    owner,
    repo,
    runUrl: `${actionsUrl}/runs/${context.runId}`,
    workflowUrl: `${actionsUrl}/workflows/advisories.yml`,
  };
  await ensureLabel(github, owner, repo);
  const issues = await existingIssues(github, owner, repo);
  for (const [id, item] of advisories) {
    const { number, action } = await syncReported(target, item, issues.get(id));
    core.info(`${id}: #${number} ${action}`);
  }
  for (const [id, issue] of issues) {
    if (!isOpen(issue) || advisories.has(id)) continue;
    await closeResolved(target, issue);
    core.info(`${id}: #${issue.number} closed`);
  }

  for (const { lockfile, code, message } of other) core.warning(`${lockfile}: ${code}: ${message}`);
  const errors = other.filter((diagnostic) => diagnostic.severity === "error");
  if (errors.length > 0) {
    core.setFailed(`cargo-deny reported ${errors.length} error(s) that are not advisories.`);
  }
}

module.exports = { syncAdvisoryIssues, parseReports, REMINDER_INTERVAL_DAYS };
