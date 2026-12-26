// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'

test.describe('Profile theme', () => {
  test('the lighter dark themes apply at once and survive a reload', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/profile')
    const appearance = await openSettingsSection(page, 'Appearance')
    const html = page.locator('html')

    await appearance.getByRole('button', { name: 'Charcoal' }).click()
    await expect(html).toHaveClass(/\bdark\b/)
    await expect(html).toHaveClass(/\btheme-charcoal\b/)

    // The choice is saved in the background, after the Charcoal save; wait
    // for it, so the reload below reads what was chosen instead of racing it.
    const warmSaved = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/auth/preferences') &&
        response.request().method() === 'PUT' &&
        response.request().postDataJSON()?.theme === 'warm',
    )
    await appearance.getByRole('button', { name: 'Warm' }).click()
    await warmSaved
    await expect(html).toHaveClass(/\btheme-warm\b/)
    await expect(html).not.toHaveClass(/\btheme-charcoal\b/)

    // The choice is stored on the server, so a fresh page load picks it up.
    await page.reload()
    await expect(html).toHaveClass(/\btheme-warm\b/)
    const stored = await page.request.get('/api/auth/preferences')
    expect((await stored.json()).theme).toBe('warm')

    // Back to following the system (light in the test browser), so the
    // account is left as it was found.
    const again = await openSettingsSection(page, 'Appearance')
    await again.getByRole('button', { name: 'Auto' }).click()
    await expect(html).not.toHaveClass(/\bdark\b/)
    await expect(html).not.toHaveClass(/\btheme-warm\b/)
  })

  test('the Borg themes apply at once and survive a reload', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/profile')
    const appearance = await openSettingsSection(page, 'Appearance')
    const html = page.locator('html')

    await appearance.getByRole('button', { name: 'Borg dark' }).click()
    await expect(html).toHaveClass(/\bdark\b/)
    await expect(html).toHaveClass(/\btheme-borg-dark\b/)

    // The choice is saved in the background, after the Borg dark save; wait
    // for it, so the reload below reads what was chosen instead of racing it.
    const lightSaved = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/auth/preferences') &&
        response.request().method() === 'PUT' &&
        response.request().postDataJSON()?.theme === 'borg-light',
    )
    await appearance.getByRole('button', { name: 'Borg light' }).click()
    await lightSaved
    await expect(html).toHaveClass(/\btheme-borg-light\b/)
    await expect(html).not.toHaveClass(/\bdark\b/)
    await expect(html).not.toHaveClass(/\btheme-borg-dark\b/)

    // The choice is stored on the server, so a fresh page load picks it up.
    await page.reload()
    await expect(html).toHaveClass(/\btheme-borg-light\b/)
    const stored = await page.request.get('/api/auth/preferences')
    expect((await stored.json()).theme).toBe('borg-light')

    // Back to following the system, so the account is left as it was found.
    const again = await openSettingsSection(page, 'Appearance')
    await again.getByRole('button', { name: 'Auto' }).click()
    await expect(html).not.toHaveClass(/\btheme-borg-light\b/)
  })
})
