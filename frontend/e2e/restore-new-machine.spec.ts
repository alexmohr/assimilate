// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Page } from '@playwright/test'
import { expect, loginAsAdmin, seededAgentId, test } from './fixtures'
import type { HookCommand, RestoreRun } from '../src/types/generated'

// The walkthrough of docs/restore-new-machine.md for a machine that comes back
// under a new hostname, with the demo's real agents and a real borg.
// db-server-01 is the machine that gets lost, media-store-01 the new one.
const LOST = 'db-server-01'
const NEW = 'media-store-01'

/**
 * Shell that writes a directory tree into the folder `$tree`: what a restore
 * can lose or change. It has modes, a setuid bit, owners that exist on neither
 * machine, a hard link, links that resolve and links that do not, empty files
 * and folders, and file names that a shell, a pattern or a JSON line trips over.
 */
const WRITE_TREE = String.raw`
set -eu
umask 022
mkdir -p "$tree/etc/app/conf.d" "$tree/srv/data" "$tree/empty/nested" "$tree/odd names"
printf 'setting = 1\n' > "$tree/etc/app/app.conf"
printf '#!/bin/sh\necho hi\n' > "$tree/srv/run.sh"
seq 1 200000 > "$tree/srv/data/large.txt"
: > "$tree/srv/data/zero"
ln "$tree/srv/data/large.txt" "$tree/srv/data/hard-link.txt"
ln -s app.conf "$tree/etc/app/current"
ln -s ../../srv/data "$tree/etc/app/data"
ln -s /nowhere/missing "$tree/dangling"
cd "$tree/odd names"
for name in 'two  spaces' ' leading space' '-dash' '.hidden' '*star?[x]' '$HOME' \
  "it's \"quoted\"" 'back\slash' 'umlaut-ü-日本' "$(printf 'new\nline')"; do
  printf '%s' "$name" > "./$name"
done
cd /
chown 4242:4343 "$tree/etc/app/app.conf"
chown -h 4242:4343 "$tree/dangling"
chmod 640 "$tree/etc/app/app.conf"
chmod 4755 "$tree/srv/run.sh"
chmod 700 "$tree/empty"
chmod 1777 "$tree/srv/data"
find "$tree" -depth -exec touch -h -d '2024-02-29 12:34:56.123456789 UTC' {} +
`

/** One line for everything in the current folder: type, mode, owner, time, name, link target. */
const LIST_TREE = String.raw`find . -printf '%y %m %U:%G %T@ %p -> %l\n' | LC_ALL=C sort
find . -type f -printf '%n %s %p\n' | LC_ALL=C sort`

function command(script: string): HookCommand {
  return { command: script, timeout_seconds: null }
}

/** Sends `data` to the API and returns its answer, failing the test on a refusal. */
async function send<T>(page: Page, method: string, path: string, data?: object): Promise<T> {
  const response = await page.request.fetch(path, { method, data })
  const body = await response.text()
  expect(response.ok(), `${method} ${path}: ${body}`).toBe(true)
  return (body === '' ? null : JSON.parse(body)) as T
}

interface Report {
  agent_id: number
  status: string
  archive_name: string | null
  error_message: string | null
}

/** Runs the schedule now and returns the archive that the agent's run wrote. */
async function backUp(page: Page, scheduleId: number, agentId: number): Promise<string> {
  await send(page, 'POST', `/api/schedules/${scheduleId}/run`)
  let report: Report | undefined
  await expect(async () => {
    const { reports } = await send<{ reports: Report[] }>(
      page,
      'GET',
      `/api/schedules/${scheduleId}/reports`,
    )
    report = reports.find((r) => r.agent_id === agentId)
    expect(report?.status).toMatch(/success|warning|failed/)
  }).toPass({ timeout: 120_000 })
  expect(report?.error_message).toBeNull()
  expect(report?.status).toBe('success')
  return report!.archive_name!
}

test('a lost machine comes back in full on another one', async ({ page }) => {
  test.setTimeout(300_000)
  await loginAsAdmin(page)
  const lostId = await seededAgentId(page, LOST)
  const newId = await seededAgentId(page, NEW)

  // A repository of its own, so that nothing the test writes shows up among
  // the seeded archives, and a folder no earlier attempt has touched.
  const id = `e2e-new-machine-${Date.now()}`
  const tree = `/srv/${id}`
  const { repo } = await send<{ repo: { id: number } }>(page, 'POST', '/api/repos/init', {
    name: id,
    repo_path: `/backup/repos/${id}`,
    ssh_user: 'borg',
    ssh_host: 'demo',
    ssh_port: 22,
    passphrase: 'demo-passphrase-123',
    encryption: 'repokey-blake2',
  })
  const yearly = '0 0 1 1 *'
  const { id: scheduleId } = await send<{ id: number }>(page, 'POST', '/api/schedules', {
    name: id,
    agent_ids: [lostId],
    repo_id: repo.id,
    cron_expression: yearly,
    backup_sources: [tree],
    // The canary is a file of its own in the archive, which the comparison
    // below would find on the new machine.
    canary_enabled: false,
    pre_backup_commands: [command(`tree='${tree}'\n${WRITE_TREE}`)],
    post_backup_commands: [command(`rm -rf '${tree}'`)],
  })

  try {
    const archive = await backUp(page, scheduleId, lostId)

    // The schedule is paused before it moves to the new machine: that gives
    // the machine access to the repository without backing it up yet.
    const expected = `/tmp/${id}`
    await send(page, 'PUT', `/api/schedules/${scheduleId}`, {
      cron_expression: yearly,
      enabled: false,
      agent_ids: [newId],
      // Runs on the new machine before its first backup: writes the tree
      // again and compares what the restore brought back with it.
      pre_backup_commands: [
        command(`tree='${expected}/tree'
${WRITE_TREE}
listing() { cd "$1"; ${LIST_TREE}; }
(listing "$tree") > '${expected}/expected.txt'
(listing '${tree}') > '${expected}/restored.txt'
diff '${expected}/expected.txt' '${expected}/restored.txt' >&2
diff -r --no-dereference "$tree" '${tree}' >&2`),
      ],
      post_backup_commands: [command(`rm -rf '${tree}' '${expected}'`)],
    })

    // Restore the whole archive onto the new machine, at the original paths.
    await page.goto(`/repos/${repo.id}?tab=archives&archive=${encodeURIComponent(archive)}`)
    await expect(page.locator('.archive-head-name')).toHaveText(archive)
    await page.getByRole('button', { name: 'Archive actions' }).click()
    await page.getByRole('menuitem', { name: 'Restore whole archive...' }).click()
    const dialog = page.getByRole('dialog', { name: 'Where to restore' })
    await expect(dialog.getByRole('radio', { name: /Original paths/ })).toBeChecked()
    await dialog.locator(`input[name="restore-agent"][value="${newId}"]`).check()
    const [response] = await Promise.all([
      page.waitForResponse((r) => r.url().endsWith('/restore')),
      dialog.getByTestId('restore-submit').click(),
    ])
    expect(response.status()).toBe(202)
    const restore = (await response.json()) as RestoreRun
    expect(restore).toMatchObject({ hostname: NEW, paths: [], target_path: '/' })

    await expect(async () => {
      const run = await send<RestoreRun>(page, 'GET', `/api/restores/${restore.id}`)
      expect(run.error_message).toBeNull()
      expect(run.status).toBe('success')
      // 15 files, 3 symbolic links, and the 2 empty folders: borg does not say
      // what kind of item it restores, so the agent counts those as files.
      expect(run.files_restored).toBe(20)
    }).toPass({ timeout: 120_000 })

    // Only now the schedule runs again. Its first command does the comparison
    // and fails the backup, naming what differs, unless the trees are equal.
    await send(page, 'PUT', `/api/schedules/${scheduleId}`, {
      cron_expression: yearly,
      enabled: true,
    })
    await backUp(page, scheduleId, newId)
  } finally {
    await send(page, 'DELETE', `/api/schedules/${scheduleId}`)
    await send(page, 'DELETE', `/api/repos/${repo.id}`)
  }
})
