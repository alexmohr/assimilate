// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, scheduleIdByName, test } from './fixtures'
import type { Locator, Page } from '@playwright/test'

/**
 * Whether a host is waited for, set where the host is: the "When the host is
 * offline" section of an agent's Power pane and of a repository host's.
 *
 * The seed marks the demo's "not always on" pair - media-store-01 and the host
 * the media-weekly repository lives on - as not always online, and leaves a
 * run waiting on media-weekly (see `.devcontainer/demo/seed-demo.sh`), because
 * waiting out a real outage against a host that never answers is not something
 * an e2e run can do.
 */
test.describe('catch-up on the host', () => {
  async function openRepoPower(page: Page, name: string): Promise<void> {
    await page.goto('/repos')
    await page.waitForLoadState('networkidle')
    await page.locator('a.list-row').filter({ hasText: name }).first().click()
    await page.waitForLoadState('networkidle')
    await page.getByRole('tab', { name: 'Settings' }).click()
    await openSettingsSection(page, 'Power & dependencies')
    await page.waitForLoadState('networkidle')
  }

  /** The Power section of the host the named repository lives on. */
  async function openRepoHostPower(page: Page, name: string): Promise<void> {
    await openRepoPower(page, name)
    await page.locator('.settings-pane').getByRole('link', { name: 'Edit on host' }).click()
    await expect(page).toHaveURL(/\/repo-hosts\/\d+/)
    // The route transition keeps the repository page mounted while it fades
    // out, and it has a "When the host is offline" section of its own.
    await expect(page.locator('.repo-detail')).toHaveCount(0)
    await page.waitForLoadState('networkidle')
  }

  /** The availability section, below the power card in the same pane. */
  function availability(page: Page): Locator {
    return page.locator('.pane-section', { hasText: 'When the host is offline' })
  }

  test('a repository host marked as not always online saves its interval and window', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    await openRepoHostPower(page, 'media-weekly')

    const section = availability(page)
    await expect(section).toContainText('Host is not always online')
    await expect(section).toContainText('15 minutes')
    await expect(section).toContainText('3 days')

    await section.getByRole('button', { name: 'Edit' }).click()
    await expect(
      section.getByRole('switch', { name: 'Host is not always online' }),
    ).toHaveAttribute('aria-checked', 'true')
    await section.locator('#availability-recheck').fill('30')
    await section.getByLabel('Stop waiting after unit').selectOption('weeks')
    await section.locator('#availability-give-up').fill('1')
    await section.getByRole('button', { name: 'Save' }).click()

    await expect(section.getByRole('button', { name: 'Edit' })).toBeVisible()
    await expect(section).toContainText('30 minutes')
    await expect(section).toContainText('1 week')

    await page.reload()
    await page.waitForLoadState('networkidle')
    await expect(availability(page)).toContainText('30 minutes')

    // Every repository on the host reads the same setting, read-only.
    await openRepoPower(page, 'database-hourly')
    await expect(availability(page)).toContainText('30 minutes')
    await expect(availability(page).getByRole('button', { name: 'Edit' })).toHaveCount(0)
  })

  test('a repository host lists what is waiting on it and can be checked on demand', async ({
    page,
  }) => {
    await loginAsAdmin(page)

    // Each repository on the host lists the schedules waiting on it, read-only.
    // Checked before "Check now" below, which finds the demo host back and
    // clears the wait.
    await openRepoPower(page, 'media-weekly')
    await expect(
      availability(page).locator('.agent-row', {
        hasText: 'Catch-up on an offline repository demo',
      }),
    ).toBeVisible()

    await page.locator('.settings-pane').getByRole('link', { name: 'Edit on host' }).click()
    await expect(page).toHaveURL(/\/repo-hosts\/\d+/)
    await expect(page.locator('.repo-detail')).toHaveCount(0)
    await page.waitForLoadState('networkidle')

    const section = availability(page)
    const waiting = section.locator('.agent-row', {
      hasText: 'Catch-up on an offline repository demo',
    })
    await expect(waiting).toBeVisible()
    await expect(waiting).toContainText('last checked')
    await expect(waiting).toContainText('next check')
    await expect(waiting).toContainText('giving up')

    // The demo's repository host does answer, so the check reports back rather
    // than leaving the button spinning.
    await section.getByRole('button', { name: 'Check now' }).click()
    await expect(page.locator('.toast').first()).toBeVisible({ timeout: 15_000 })
  })

  /** An agent reconnects on its own, so there is no interval and nothing to check. */
  test('an agent marked as not always online has a window but no re-check', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/media-store-01?tab=settings&section=power')
    await page.waitForLoadState('networkidle')

    const section = availability(page)
    await expect(section).toContainText('Host is not always online')
    await expect(section).toContainText('Yes')
    await expect(section).not.toContainText('Re-check every')
    await expect(section.getByRole('button', { name: 'Check now' })).toHaveCount(0)

    await section.getByRole('button', { name: 'Edit' }).click()
    await expect(section.locator('#availability-recheck')).toHaveCount(0)
    // By name: a window of "Never" has no number, only the choice itself.
    await expect(section.getByLabel('Stop waiting after', { exact: true })).toBeVisible()
  })

  /** Off is the default: an unreachable always-on host is simply a failure. */
  test('a repository host that is not marked says an unreachable host is a failure', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    await openRepoHostPower(page, 'server-daily')

    const section = availability(page)
    await expect(section).toContainText('fails like any other error')
  })
})

/**
 * A catch-up whose agent is gone again by the time the run is sent closes its
 * report as failed, with the reason, rather than leaving it pending. The seed
 * leaves one behind on "Media share nightly", ten days back, so the page that
 * shows it can be checked without timing a disconnect against a real one.
 */
test.describe('a catch-up that never reaches its agent', () => {
  test('is settled as failed with its reason on the schedule page', async ({ page }) => {
    await loginAsAdmin(page)
    const id = await scheduleIdByName(page, 'Media share nightly')
    await page.goto(`/schedules/${id}`)
    await page.waitForLoadState('networkidle')

    // Two runs of the seeded fortnight failed: the unsent catch-up ten days
    // back and the lock timeout four days back. The strip reads oldest
    // first, so the catch-up is the first failed pill.
    const runs = page.locator('.runs-section')
    const failed = runs.locator('.run-pill.run-tone--failed')
    await expect(failed).toHaveCount(2)
    await failed.first().click()

    const detail = runs.locator('.run-detail')
    await expect(detail.locator('.badge', { hasText: 'Failed' })).toBeVisible()
    await expect(detail).toContainText(
      "not run: agent 'media-store-01' was not connected when the catch-up run was sent",
    )
  })
})
