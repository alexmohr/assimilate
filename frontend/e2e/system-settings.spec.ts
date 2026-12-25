// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { Locator, Page } from '@playwright/test'
import { expect, loginAsAdmin, mockSystemVersion, openSettingsSection, test } from './fixtures'

/**
 * Opens the System page's Settings section card (the page opens on Version),
 * where the form with the time zone, the public URL and the duration settings
 * lives.
 */
async function openSystemSettings(page: Page): Promise<Locator> {
  await page.goto('/system')
  return openSettingsForm(page)
}

/** Opens the Settings section and every folded row of its form. */
async function openSettingsForm(page: Page): Promise<Locator> {
  const settings = await openSettingsSection(page, 'Settings')
  const heads = settings.locator('.disclosure-head')
  await expect(heads).toHaveCount(6, { timeout: 10_000 })
  for (const head of await heads.all()) {
    if ((await head.getAttribute('aria-expanded')) !== 'true') await head.click()
  }
  return settings
}

/** Sets a duration setting: the unit first, which shows the number if it was Forever. */
async function setDuration(
  settings: Locator,
  label: string,
  amount: string,
  unit: string,
): Promise<void> {
  const row = settings
    .locator('.pane-row')
    .filter({ has: settings.page().getByText(label, { exact: true }) })
  await row.getByRole('combobox').selectOption(unit)
  await row.getByRole('spinbutton').fill(amount)
}

async function saveSettings(page: Page, settings: Locator): Promise<void> {
  const saved = page.waitForResponse(
    (resp) => resp.url().endsWith('/api/system/settings') && resp.request().method() === 'PUT',
  )
  await settings.getByRole('button', { name: 'Save', exact: true }).click()
  expect((await saved).ok()).toBe(true)
}

/** Puts back a stored setting through the API, whatever unit the page shows it in. */
async function restoreSettings(page: Page, original: Record<string, unknown>): Promise<void> {
  expect((await page.request.put('/api/system/settings', { data: original })).ok()).toBe(true)
}

async function storedSettings(page: Page): Promise<Record<string, unknown>> {
  return (await (await page.request.get('/api/system/settings')).json()) as Record<string, unknown>
}

async function interceptSystemApis(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/system/ssh-public-key',
    async (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ public_key: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA test-key' }),
      }),
  )
  await page.route(
    (url) => url.pathname === '/api/system/settings',
    async (route) => {
      if (route.request().method() === 'GET') {
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            timezone: 'UTC',
            retention_days: 7,
            report_retention_days: 365,
            failed_report_retention_days: 365,
            system_event_retention_days: 90,
            notification_delivery_retention_days: 30,
            run_event_retention_days: 90,
            archive_index_retention_days: 0,
            backup_stall_timeout_secs: 3600,
            started_run_limit_hours: 48,
            session_idle_timeout_minutes: 480,
            borg_query_timeout_secs: 300,
          }),
        })
      }
      return route.continue()
    },
  )
  await mockSystemVersion(page)
}

test('the settings fold to a line each, and an invalid address opens its row', async ({ page }) => {
  await loginAsAdmin(page)
  await interceptSystemApis(page)
  await page.goto('/system')
  const settings = await openSettingsSection(page, 'Settings')
  const row = (title: string) => settings.locator('.disclosure-head', { hasText: title })
  await expect(row('Time out after')).toContainText('Borg queries 5 minutes', { timeout: 10_000 })
  await expect(settings.getByLabel('Borg queries', { exact: true })).toBeHidden()

  const url = page.locator('#settings-public-url')
  await row('Public URL').click()
  await url.fill('not an address')
  await row('Public URL').click()
  await expect(url).toBeHidden()
  await settings.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(url).toBeVisible()
})

test('system settings page renders each timeout in its natural unit', async ({ page }) => {
  await loginAsAdmin(page)
  await interceptSystemApis(page)
  const settings = await openSystemSettings(page)
  const timeouts = settings.getByRole('group', { name: 'Time out after' })
  await expect(timeouts).toBeVisible({ timeout: 10_000 })
  await expect(timeouts.getByLabel('Borg queries', { exact: true })).toHaveValue('5')
  await expect(timeouts.getByLabel('Borg queries unit')).toHaveValue('minutes')
  await expect(timeouts.getByLabel('Idle session', { exact: true })).toHaveValue('8')
})

test('system settings page renders report retention under Keep history for', async ({ page }) => {
  await loginAsAdmin(page)
  await interceptSystemApis(page)
  const settings = await openSystemSettings(page)
  const keepFor = settings.getByRole('group', { name: 'Keep history for' })
  await expect(keepFor).toBeVisible({ timeout: 10_000 })
  await expect(keepFor.getByLabel('Reports', { exact: true })).toHaveValue('1')
  await expect(keepFor.getByLabel('Reports unit', { exact: true })).toHaveValue('years')
  await expect(keepFor.getByLabel('Failed reports', { exact: true })).toHaveValue('1')
  await expect(keepFor.getByLabel('System events', { exact: true })).toHaveValue('90')
  await expect(keepFor.getByLabel('Notification deliveries', { exact: true })).toHaveValue('30')
  // Kept forever: the unit alone, under the setting's own name.
  await expect(keepFor.getByLabel('Archive browse indexes', { exact: true })).toHaveValue('forever')
  // The legacy catch-all retention_days has no row of its own any more.
  await expect(keepFor.getByRole('combobox')).toHaveCount(6)
})

test('admin can update borg timeout and save settings', async ({ page }) => {
  await loginAsAdmin(page)
  await interceptSystemApis(page)

  let savedBody: Record<string, unknown> | null = null
  await page.route(
    (url) => url.pathname === '/api/system/settings',
    async (route) => {
      if (route.request().method() === 'PUT') {
        savedBody = (await route.request().postDataJSON()) as Record<string, unknown>
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            timezone: 'UTC',
            retention_days: 7,
            report_retention_days: 365,
            failed_report_retention_days: 365,
            system_event_retention_days: 90,
            notification_delivery_retention_days: 30,
            run_event_retention_days: 90,
            archive_index_retention_days: 0,
            backup_stall_timeout_secs: 3600,
            started_run_limit_hours: 48,
            session_idle_timeout_minutes: 480,
            borg_query_timeout_secs: 600,
          }),
        })
      }
      // The page loads the mocked settings, not whatever this server holds.
      return route.fallback()
    },
  )

  const settings = await openSystemSettings(page)
  const input = page.locator('#settings-borg-timeout')
  await expect(input).toBeVisible({ timeout: 10_000 })

  await setDuration(settings, 'Borg queries', '10', 'minutes')
  await settings.getByRole('button', { name: 'Save', exact: true }).click()

  await expect(async () => {
    expect(savedBody).not.toBeNull()
    expect((savedBody as Record<string, unknown>).borg_query_timeout_secs).toBe(600)
  }).toPass({ timeout: 5_000 })
})

test('admin can set how long archive browse indexes are kept', async ({ page }) => {
  await loginAsAdmin(page)
  const original = await storedSettings(page)
  const settings = await openSystemSettings(page)
  await expect(settings.getByLabel('Borg queries', { exact: true })).toBeVisible({
    timeout: 10_000,
  })

  try {
    await setDuration(settings, 'Archive browse indexes', '3', 'weeks')
    await saveSettings(page, settings)
    await page.reload()
    await openSettingsForm(page)
    const amount = settings.getByLabel('Archive browse indexes', { exact: true })
    await expect(amount).toHaveValue('3', { timeout: 10_000 })
    expect((await storedSettings(page)).archive_index_retention_days).toBe(21)

    await settings.getByLabel('Archive browse indexes unit').selectOption('forever')
    await saveSettings(page, settings)
    expect((await storedSettings(page)).archive_index_retention_days).toBe(0)
  } finally {
    await restoreSettings(page, original)
  }
})

test('admin can set the public URL used in notification links', async ({ page }) => {
  await loginAsAdmin(page)
  const settings = await openSystemSettings(page)
  const input = page.locator('#settings-public-url')
  await expect(input).toBeVisible({ timeout: 10_000 })
  const original = await input.inputValue()

  const save = async (url: string): Promise<void> => {
    await input.fill(url)
    const saved = page.waitForResponse(
      (resp) => resp.url().endsWith('/api/system/settings') && resp.request().method() === 'PUT',
    )
    await settings.getByRole('button', { name: 'Save', exact: true }).click()
    expect((await saved).ok()).toBe(true)
  }

  // The server keeps only the origin, so the trailing slash typed here is gone on reload.
  await save('https://backups.example.com/')
  await page.reload()
  await openSettingsForm(page)
  await expect(input).toHaveValue('https://backups.example.com', { timeout: 10_000 })

  await save(original)
})

test('admin changes the borg timeout and it persists without a restart', async ({ page }) => {
  await loginAsAdmin(page)
  const original = await storedSettings(page)
  const settings = await openSystemSettings(page)
  const input = page.locator('#settings-borg-timeout')
  await expect(input).toBeVisible({ timeout: 10_000 })

  try {
    await setDuration(settings, 'Borg queries', '15', 'minutes')
    await saveSettings(page, settings)
    await page.reload()
    await openSettingsForm(page)
    await expect(input).toHaveValue('15', { timeout: 10_000 })
    expect((await storedSettings(page)).borg_query_timeout_secs).toBe(900)
  } finally {
    await restoreSettings(page, original)
  }
})

test('admin sets the stalled-backup and longest-backup limits and they persist', async ({
  page,
}) => {
  await loginAsAdmin(page)
  const original = await storedSettings(page)
  const settings = await openSystemSettings(page)
  const timeouts = settings.getByRole('group', { name: 'Time out after' })
  const stall = timeouts.getByLabel('Stalled backup', { exact: true })
  const limit = timeouts.getByLabel('Longest backup', { exact: true })
  await expect(stall).toBeVisible({ timeout: 10_000 })

  try {
    await setDuration(settings, 'Stalled backup', '30', 'minutes')
    await setDuration(settings, 'Longest backup', '36', 'hours')
    await saveSettings(page, settings)
    await page.reload()
    await openSettingsForm(page)
    await expect(stall).toHaveValue('30', { timeout: 10_000 })
    await expect(limit).toHaveValue('36')
    const stored = await storedSettings(page)
    expect(stored.backup_stall_timeout_secs).toBe(1800)
    expect(stored.started_run_limit_hours).toBe(36)
  } finally {
    await restoreSettings(page, original)
  }
})

test('admin sets the limit for a stalled database dump and it persists', async ({ page }) => {
  await loginAsAdmin(page)
  const original = await storedSettings(page)
  const settings = await openSystemSettings(page)
  const limit = settings
    .getByRole('group', { name: 'Database dumps' })
    .getByLabel('Stalled dump', { exact: true })
  await expect(limit).toBeVisible({ timeout: 10_000 })

  try {
    await setDuration(settings, 'Stalled dump', '12', 'hours')
    await saveSettings(page, settings)
    await page.reload()
    await openSettingsForm(page)
    await expect(limit).toHaveValue('12', { timeout: 10_000 })
    expect((await storedSettings(page)).dump_stall_timeout_secs).toBe(43_200)
  } finally {
    await restoreSettings(page, original)
  }
})

test('a limit that is out of range cannot be saved and can be discarded', async ({ page }) => {
  await loginAsAdmin(page)
  await interceptSystemApis(page)
  const settings = await openSystemSettings(page)
  const save = settings.getByRole('button', { name: 'Save', exact: true })
  const stall = settings.getByLabel('Stalled backup', { exact: true })
  await expect(stall).toHaveValue('1', { timeout: 10_000 })
  await expect(save).toBeDisabled()

  await setDuration(settings, 'Stalled backup', '5', 'minutes')
  await expect(settings.getByRole('alert')).toHaveText('At least 15 minutes.')
  await expect(save).toBeDisabled()

  await settings.getByRole('button', { name: 'Discard' }).click()
  await expect(stall).toHaveValue('1')
  await expect(settings.getByLabel('Stalled backup unit')).toHaveValue('hours')
  await expect(settings.getByRole('alert')).toHaveCount(0)
})

test('the deployment panel shows the secure cookies setting read-only', async ({ page }) => {
  await loginAsAdmin(page)
  await page.goto('/system')
  const deployment = await openSettingsSection(page, 'Deployment')
  // The demo leaves ASSIMILATE_SECURE_COOKIES unset, so the fail-safe default applies.
  await expect(deployment.locator('#deployment-secure-cookies')).toHaveText('On')
  await expect(deployment.getByText('ASSIMILATE_SECURE_COOKIES')).toBeVisible()
})

test('database storage has its own page under Settings', async ({ page }) => {
  await loginAsAdmin(page)
  await openSystemSettings(page)
  await expect(page.locator('#settings-public-url')).toBeVisible({ timeout: 10_000 })
  await expect(page.getByText('Total database size')).toHaveCount(0)

  // The sidebar's Settings group, not the page's Settings section card.
  const nav = page.locator('.nav')
  await nav.getByRole('button', { name: 'Settings' }).click()
  await nav.getByRole('link', { name: 'Database', exact: true }).click()
  await expect(page).toHaveURL(/\/database-storage$/)
  await expect(page.getByRole('heading', { name: 'Database Storage' })).toBeVisible()
  await expect(page.getByText('Total database size')).toBeVisible({ timeout: 10_000 })
  await expect(page.locator('.storage-name', { hasText: 'backup_reports' })).toBeVisible()
})
