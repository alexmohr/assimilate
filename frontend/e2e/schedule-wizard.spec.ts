// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

/**
 * A new backup schedule through every step of the wizard: basics, sources,
 * targets, power, timing, retention, advanced and review. schedules.spec.ts
 * covers an integrity check, which skips retention and advanced; this one is
 * a backup, asks for database dumps on web-server-01 - which has them turned
 * off (see `.devcontainer/demo/seed-demo.sh`) - and is created paused, so it
 * never runs. The test removes it again.
 */
test.describe('New schedule wizard', () => {
  test('a paused backup schedule through every step, with its review', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/schedules')
    await page.getByRole('link', { name: 'New', exact: true }).click()
    await expect(page).toHaveURL(/\/schedules\/new$/)

    const rail = page.getByRole('navigation', { name: 'Schedule steps' })
    const current = page.locator('.wizard-step--current')
    const foot = page.locator('.wizard-foot')
    const next = foot.getByRole('button', { name: 'Continue' })
    const create = foot.getByRole('button', { name: 'Create schedule', exact: true })

    // Basics. A backup has eight steps.
    await expect(rail.getByRole('button')).toHaveCount(8)
    await expect(next).toBeDisabled()
    await expect(foot).toContainText('Needs a name to continue.')
    const name = `e2e wizard backup ${Date.now()}`
    await page.locator('#schedule-name').fill(name)
    await expect(page.locator('#schedule-type')).toHaveValue('backup')
    const enabled = page.getByRole('switch', { name: 'Enabled' })
    if ((await enabled.getAttribute('aria-checked')) === 'true') await enabled.click()
    await expect(enabled).toHaveAttribute('aria-checked', 'false')
    await next.click()

    // Sources: a host and what to read from it - here only /etc, as this
    // schedule's own files, plus the host's databases.
    await expect(current).toContainText('Sources')
    await expect(foot).toContainText('Needs at least one host to continue.')
    await page.locator('.multi-select-trigger').click()
    await page.getByRole('checkbox', { name: 'Production Web Server' }).check()
    await page.locator('.multi-select-trigger').click()
    await page
      .getByRole('radiogroup', { name: 'Files' })
      .getByRole('radio', { name: 'Own files' })
      .click()
    const ownFiles = page.locator('.own-files')
    await ownFiles.getByRole('button', { name: 'Edit' }).click()
    await ownFiles.locator('#file-sources-paths').fill('/etc')
    await ownFiles.getByRole('button', { name: 'Save' }).click()
    await expect(ownFiles.locator('.path-item')).toHaveText(['/etc'])

    // Taking databases says up front that this host has none set up.
    await expect(page.getByTestId('source-not-set-up-databases')).toHaveCount(0)
    await page.getByRole('switch', { name: 'Databases' }).click()
    const mismatch = page.getByTestId('source-not-set-up-databases')
    await expect(mismatch).toContainText('No databases will be dumped on 1 host')
    await expect(mismatch.getByRole('link')).toHaveAttribute('href', /\/agents\/web-server-01\?/)
    await next.click()

    // Targets: the first repository is preselected.
    await expect(current).toContainText('Targets')
    await expect(page.locator('.order-item')).toHaveCount(1)
    await next.click()

    // Power and Timing need nothing: each host's own wake setting, and a
    // prefilled cron expression.
    await expect(current).toContainText('Power')
    await next.click()
    await expect(current).toContainText('Timing')
    await next.click()

    // Retention: what is kept, prefilled.
    await expect(current).toContainText('Retention')
    await expect(page.locator('#keep-daily')).not.toHaveValue('')
    await next.click()

    // Advanced: the options most schedules leave alone.
    await expect(current).toContainText('Advanced')
    await next.click()

    // Review: nothing missing, and every block says what will be made.
    await expect(current).toContainText('Review')
    await expect(page.locator('.wizard-note--success')).toContainText(
      'Each of 1 host writes 1 copy',
    )
    const review = page.locator('.review-grid')
    await expect(review).toContainText(name)
    await expect(review).toContainText('Backup')
    await expect(review).toContainText('Created paused')
    await expect(review).toContainText('Production Web Server')
    await expect(review).toContainText('/etc')

    // A block's Edit goes back to the step that owns it, and the rail returns.
    await review
      .locator('.review-block')
      .filter({ hasText: 'Sources' })
      .getByRole('button', { name: 'Edit' })
      .click()
    await expect(current).toContainText('Sources')
    await rail.getByRole('button', { name: /Review/ }).click()
    await expect(current).toContainText('Review')

    const [created] = await Promise.all([
      page.waitForResponse(
        (resp) => resp.url().endsWith('/api/schedules') && resp.request().method() === 'POST',
      ),
      create.click(),
    ])
    expect(created.ok()).toBe(true)
    expect(created.request().postDataJSON()).toMatchObject({
      name,
      enabled: false,
      files_mode: 'own',
      backup_sources: ['/etc'],
      database_backup_enabled: true,
    })
    const { id } = (await created.json()) as { id: number }
    try {
      // The new schedule's own page carries the same warning.
      await expect(page).toHaveURL(new RegExp(`/schedules/${id}$`))
      await expect(page.getByRole('heading', { name })).toBeVisible()
      await expect(page.getByTestId('source-not-set-up-databases')).toBeVisible()
    } finally {
      const removed = await page.request.delete(`/api/schedules/${id}`)
      expect(removed.ok()).toBe(true)
    }
  })

  test('a paused schedule from the database host template', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/schedules/new')
    const foot = page.locator('.wizard-foot')
    const next = foot.getByRole('button', { name: 'Continue' })
    const current = page.locator('.wizard-step--current')

    const name = `e2e wizard template ${Date.now()}`
    await page.locator('#schedule-name').fill(name)
    await page.getByRole('switch', { name: 'Enabled' }).click()
    await page.locator('#schedule-template').selectOption({ label: 'Database host' })
    await expect(page.getByTestId('template-kept')).toHaveCount(0)
    await next.click()

    // The template's paths are filled in, with what to know about them, and
    // web-server-01 has no databases to dump.
    await expect(current).toContainText('Sources')
    await page.locator('.multi-select-trigger').click()
    await page.getByRole('checkbox', { name: 'Production Web Server' }).check()
    await page.locator('.multi-select-trigger').click()
    await expect(page.locator('.own-files .path-item').first()).toHaveText('/etc')
    await expect(page.getByTestId('template-paths-exist')).toContainText('/etc')
    await expect(page.getByTestId('template-notes')).toContainText('private keys')
    await expect(page.getByTestId('template-databases-dumped')).toContainText('/var/lib/mysql')
    await expect(page.getByTestId('source-not-set-up-databases')).toBeVisible()

    // Without dumps the excluded live files would be lost without a word.
    const databases = page.getByRole('switch', { name: 'Databases' })
    await databases.click()
    await expect(page.getByTestId('template-databases-lost')).toBeVisible()
    await databases.click()
    await expect(page.getByTestId('template-databases-lost')).toHaveCount(0)

    await page
      .getByRole('navigation', { name: 'Schedule steps' })
      .getByRole('button', { name: /Review/ })
      .click()
    await expect(current).toContainText('Review')

    const [created] = await Promise.all([
      page.waitForResponse(
        (resp) => resp.url().endsWith('/api/schedules') && resp.request().method() === 'POST',
      ),
      foot.getByRole('button', { name: 'Create schedule', exact: true }).click(),
    ])
    expect(created.ok()).toBe(true)
    const { id } = (await created.json()) as { id: number }
    try {
      expect(created.request().postDataJSON()).toMatchObject({
        name,
        enabled: false,
        files_mode: 'own',
        backup_sources: ['/etc'],
        exclude_patterns_raw: expect.stringContaining('/var/lib/postgresql'),
        database_backup_enabled: true,
        cron_expression: '30 1 * * *',
        keep_hourly: 0,
        keep_daily: 14,
      })
      await expect(page.getByRole('heading', { name })).toBeVisible()
    } finally {
      const removed = await page.request.delete(`/api/schedules/${id}`)
      expect(removed.ok()).toBe(true)
    }
  })
})
