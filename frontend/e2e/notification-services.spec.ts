// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, openSettingsSection, test } from './fixtures'

/**
 * The messaging services, one after another through the wizard and "Send
 * test". No message leaves the server: the ntfy and Gotify channels point at
 * an address it refuses to connect to, which also shows how a failed test
 * reads, and for the others the test's answer is given here.
 */
const SECRET = 'e2eMARKERsecret'

const SERVICES = [
  {
    type: 'ntfy',
    label: 'ntfy',
    fields: { Server: 'http://127.0.0.1:9', Topic: 'e2e-backups' },
    secretLabel: 'Access token',
    secret: SECRET,
    reachesServer: true,
  },
  {
    type: 'gotify',
    label: 'Gotify',
    fields: { Server: 'http://127.0.0.1:9' },
    secretLabel: 'App token',
    secret: SECRET,
    reachesServer: true,
  },
  {
    type: 'telegram',
    label: 'Telegram',
    fields: { 'Chat ID': '-1001234567890' },
    secretLabel: 'Bot token',
    secret: `123456:${SECRET}`,
    reachesServer: false,
  },
  {
    type: 'pushover',
    label: 'Pushover',
    fields: { 'User key': 'e2euserkey' },
    secretLabel: 'App token',
    secret: SECRET,
    reachesServer: false,
  },
  {
    type: 'slack',
    label: 'Slack',
    fields: {},
    secretLabel: 'Webhook URL',
    secret: `https://hooks.slack.com/services/${SECRET}`,
    reachesServer: false,
  },
  {
    type: 'discord',
    label: 'Discord',
    fields: {},
    secretLabel: 'Webhook URL',
    secret: `https://discord.com/api/webhooks/1/${SECRET}`,
    reachesServer: false,
  },
] as const

test.describe('Messaging service channels', () => {
  for (const service of SERVICES) {
    test(`creates a ${service.label} channel and sends it a test`, async ({ page }) => {
      await loginAsAdmin(page)
      await page.goto('/notifications/new')
      await page.locator('#channel-type').selectOption(service.type)
      const name = `e2e ${service.type} ${Date.now()}`
      await page.locator('#channel-name').fill(name)
      for (const [label, value] of Object.entries(service.fields)) {
        await page.getByLabel(label).fill(value)
      }
      const secret = page.getByLabel(service.secretLabel)
      await expect(secret).toHaveAttribute('type', 'password')
      await secret.fill(service.secret)

      const foot = page.locator('.wizard-foot')
      for (let step = 0; step < 4; step++) {
        await foot.getByRole('button', { name: 'Continue' }).click()
      }
      const review = page.locator('.review-grid')
      await expect(review).toContainText(service.label)
      await expect(review).not.toContainText(SECRET)

      const [created] = await Promise.all([
        page.waitForResponse(
          (resp) =>
            resp.url().endsWith('/api/notifications/channels') &&
            resp.request().method() === 'POST',
        ),
        foot.getByRole('button', { name: 'Create channel', exact: true }).click(),
      ])
      expect(created.ok()).toBe(true)
      expect(await created.text()).not.toContain(SECRET)
      const { id } = (await created.json()) as { id: number }
      try {
        await expect(page).toHaveURL(new RegExp(`/notifications/channels/${id}`))
        const delivery = await openSettingsSection(page, 'Delivery')
        await expect(delivery.locator('.info-grid')).toContainText(`${service.secretLabel}Saved`)
        const listed = await page.request.get('/api/notifications/channels')
        expect(await listed.text()).not.toContain(SECRET)

        if (!service.reachesServer) {
          await page.route(`**/api/notifications/channels/${id}/test`, (route) =>
            route.fulfill({ status: 204 }),
          )
        }
        await page.getByRole('button', { name: 'More channel actions' }).click()
        await page.getByRole('menuitem', { name: 'Send test' }).click()
        await expect(
          page.getByText(
            service.reachesServer
              ? new RegExp(`Test to ${name} failed: .*private/reserved address`)
              : `Test sent to ${name}`,
          ),
        ).toBeVisible()
      } finally {
        const removed = await page.request.delete(`/api/notifications/channels/${id}`)
        expect(removed.ok()).toBe(true)
      }
    })
  }

  test('asks for the token again when an ntfy channel moves to another server', async ({
    page,
  }) => {
    await loginAsAdmin(page)
    const created = await page.request.post('/api/notifications/channels', {
      data: {
        name: `e2e ntfy move ${Date.now()}`,
        channel_type: 'ntfy',
        config: { server_url: 'https://ntfy.example.com', topic: 'e2e-backups' },
        secret: SECRET,
      },
    })
    expect(created.ok()).toBe(true)
    const { id } = (await created.json()) as { id: number }
    try {
      await page.goto(`/notifications/channels/${id}`)
      const delivery = await openSettingsSection(page, 'Delivery')
      await delivery.getByRole('button', { name: 'Edit' }).click()
      const save = delivery.getByRole('button', { name: 'Save', exact: true })
      await delivery.getByLabel('Server').fill('https://ntfy.other.example')
      await expect(delivery).toContainText('Enter the access token again')
      await save.click()
      await expect(delivery).toContainText('enter the ntfy access token again')

      await delivery.getByLabel('Remove the saved token').check()
      await save.click()
      await expect(delivery.locator('.info-grid')).toContainText('Access tokenNone')
      await expect(delivery.locator('.info-grid')).toContainText('https://ntfy.other.example')
    } finally {
      const removed = await page.request.delete(`/api/notifications/channels/${id}`)
      expect(removed.ok()).toBe(true)
    }
  })
})
