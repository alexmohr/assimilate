// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Locator, Page } from '@playwright/test'
import { demoSql } from './demoContainer'
import { expect, loginAsAdmin, loginAsViewer, openSettingsSection, test } from './fixtures'
import { makeQueuedJob } from '../src/test-utils/jobQueue'
import type { JobQueueResponse } from '../src/types/generated'

function jobs(page: Page, state: 'Waiting' | 'Running'): Locator {
  return page.getByRole('region', { name: state, exact: true })
}

/** Saves one of the limits on the System page, or clears it. */
async function saveLimit(page: Page, limit: string): Promise<void> {
  await page.goto('/system')
  const settings = await openSettingsSection(page, 'Settings')
  await settings.getByRole('button', { name: 'Jobs at the same time' }).click()
  await settings.getByLabel('On this server', { exact: true }).fill(limit)
  const saved = page.waitForResponse(
    (resp) => resp.url().endsWith('/api/system/settings') && resp.request().method() === 'PUT',
  )
  await settings.getByRole('button', { name: 'Save', exact: true }).click()
  expect((await saved).ok()).toBe(true)
}

test.describe('Job queue', () => {
  test('shows what runs, what waits and why, and cancels a waiting job', async ({ page }) => {
    const running = makeQueuedJob({
      id: 'e2e-running',
      state: 'running',
      waiting_for: [],
      started_at: new Date(Date.now() - 65_000).toISOString(),
    })
    const waiting = makeQueuedJob({
      id: 'e2e-waiting',
      hostname: 'db-01',
      repo_name: 'nas-hourly',
      waiting_for: ['overall_limit', 'repository_host_limit'],
      queued_at: new Date(Date.now() - 125_000).toISOString(),
    })
    const queue: JobQueueResponse = {
      jobs: [running, waiting],
      limits: { overall: 1, per_repo_host: 1, per_agent: 0 },
    }
    await loginAsAdmin(page)
    await page.route('**/api/jobs', (route) => route.fulfill({ json: queue }))
    await page.route('**/api/jobs/e2e-waiting/cancel', (route) => {
      queue.jobs = [running]
      return route.fulfill({ status: 202 })
    })

    await page.goto('/')
    await page.getByRole('link', { name: 'Queue', exact: true }).click()
    await expect(jobs(page, 'Running')).toContainText('web-01')
    await expect(jobs(page, 'Running')).toContainText(/1m \d+s/)

    const row = jobs(page, 'Waiting').getByRole('row').filter({ hasText: 'db-01' })
    await expect(row).toContainText('the limit of jobs on this server')
    await expect(row).toContainText('the limit of jobs on nas.example.com')
    await expect(row).toContainText(/2m \d+s/)
    await expect(page.getByTestId('job-limits')).toContainText(
      '1 on this server, 1 per repository host',
    )

    await row.getByRole('button', { name: /^Cancel/ }).click()
    await expect(jobs(page, 'Waiting')).toContainText('No job waits.')
    await expect(jobs(page, 'Running')).toContainText('web-01')
  })

  test('a limit saved on the System page is in force on the queue', async ({ page }) => {
    await loginAsAdmin(page)
    const before = (await (await page.request.get('/api/system/settings')).json()) as {
      max_concurrent_jobs: number
    }
    // Far above what the demo runs, so nothing else has to wait for it.
    await saveLimit(page, '500')
    try {
      await page.goto('/queue')
      await expect(page.getByTestId('job-limits')).toContainText('500 on this server')
    } finally {
      const kept = before.max_concurrent_jobs
      await saveLimit(page, kept === 0 ? '' : String(kept))
    }
  })

  // The queue never held it, as after a restart of the server. Its host never
  // connects in the demo, so nothing but the cancel ends it.
  test('lists a running backup the queue lost, and cancels it', async ({ page }) => {
    const runId = `e2e-lost-${Date.now()}`
    demoSql(
      `INSERT INTO backup_reports
         (agent_id, repo_id, schedule_id, run_id, started_at, finished_at, status)
       SELECT st.agent_id, s.repo_id, s.id, '${runId}', NOW(), NOW(), 'started'
       FROM schedules s JOIN schedule_targets st ON st.schedule_id = s.id
       WHERE s.name = 'Windows file server'`,
    )
    try {
      await loginAsAdmin(page)
      await page.goto('/queue')
      const row = jobs(page, 'Running').getByRole('row').filter({ hasText: 'win-files-01' })
      await expect(row).toHaveCount(1)
      await expect(row).toContainText('Backup')
      await expect(row).toContainText('Windows file server')

      await row.getByRole('button', { name: /^Cancel/ }).click()
      await expect(page.getByText('Stopping the backup')).toBeVisible()
      await expect(page.getByRole('row').filter({ hasText: 'win-files-01' })).toHaveCount(0)
    } finally {
      demoSql(`DELETE FROM backup_reports WHERE run_id = '${runId}'`)
    }
  })

  test('someone who may only look can open the queue', async ({ page }) => {
    await loginAsViewer(page)
    const answered = page.waitForResponse((resp) => resp.url().endsWith('/api/jobs'))
    await page.goto('/queue')
    expect((await answered).ok()).toBe(true)
    await expect(page.getByRole('heading', { name: 'Queue', exact: true })).toBeVisible()
    await expect(page.getByTestId('job-limits')).toBeVisible()
  })

  test('a job that is not there cannot be cancelled', async ({ page }) => {
    await loginAsAdmin(page)
    const id = '00000000-0000-4000-8000-000000000000'
    const response = await page.request.post(`/api/jobs/${id}/cancel`)
    expect(response.status()).toBe(404)
  })
})
