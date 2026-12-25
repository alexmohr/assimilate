// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'

/**
 * An admin switches a weekly summary report on, looks at it and sends one.
 * No email leaves the server: nothing listens on the channel's SMTP port,
 * which also shows how a failed report reads.
 */
test('switches on, previews and sends a summary report', async ({ page }) => {
  await loginAsAdmin(page)
  const name = `e2e report ${Date.now()}`
  const created = await page.request.post('/api/notifications/channels', {
    data: {
      name,
      channel_type: 'email',
      config: {
        smtp_host: '127.0.0.1',
        smtp_port: 9,
        smtp_user: '',
        smtp_password: '',
        from_address: 'backup@example.com',
        to_addresses: ['admin@example.com'],
        security: 'none',
      },
    },
  })
  expect(created.ok()).toBe(true)
  const { id } = (await created.json()) as { id: number }
  try {
    await page.goto(`/notifications/channels/${id}`)
    const report = await openSettingsSection(page, 'Summary report')
    await expect(report.locator('.info-grid')).toContainText('Off')

    await report.getByRole('button', { name: 'Edit' }).click()
    await report.getByLabel('Frequency').selectOption('weekly')
    await report.getByLabel('Day').selectOption('friday')
    await report.getByLabel('Time').fill('06:30')
    await report.getByRole('button', { name: 'Save', exact: true }).click()
    await expect(report.locator('.info-grid')).toContainText('Weekly on Friday at 06:30')
    await page.reload()
    await expect(report.locator('.info-grid')).toContainText('Weekly on Friday at 06:30')

    await report.getByRole('button', { name: 'Preview' }).click()
    const dialog = page.getByRole('dialog')
    await expect(dialog).toContainText('Weekly backup report')
    const email = dialog.locator('iframe').contentFrame()
    await expect(email.getByRole('heading', { name: 'Weekly backup report' })).toBeVisible()
    await expect(email.getByRole('heading', { name: 'Agents' })).toBeVisible()
    await dialog.getByRole('button', { name: 'Close' }).click()

    await report.getByRole('button', { name: 'Send now' }).click()
    await expect(page.getByText(`Summary report to ${name} failed`)).toBeVisible()
    await page.route(`**/api/notifications/channels/${id}/report/send`, (route) =>
      route.fulfill({ status: 204 }),
    )
    await report.getByRole('button', { name: 'Send now' }).click()
    await expect(page.getByText(`Summary report sent to ${name}`)).toBeVisible()
  } finally {
    const removed = await page.request.delete(`/api/notifications/channels/${id}`)
    expect(removed.ok()).toBe(true)
  }
})
