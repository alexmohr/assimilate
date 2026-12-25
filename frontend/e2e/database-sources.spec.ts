// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { expect, loginAsAdmin, test } from './fixtures'

test.describe('database sources', () => {
  test('names the engine every source runs', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=databases')

    await page.locator('.disclosure-head', { hasText: 'Settings' }).click()

    const row = (name: string) => page.locator('tbody tr', { hasText: name })
    for (const [name, engine] of [
      ['shop/orders-db', 'PostgreSQL'],
      ['wiki-db', 'MariaDB'],
      ['chat/mongo', 'MongoDB'],
      ['MariaDB on this host', 'Host server'],
      ['vault/vaultwarden', 'SQLite'],
      ['SQLite on this host', 'Host server'],
      ['cache', 'Redis'],
      ['chat/sessions', 'Valkey'],
      ['metrics', 'InfluxDB 2'],
      ['home-assistant-influx', 'InfluxDB 1'],
    ] as const) {
      await expect(row(name)).toContainText(engine)
    }
    await expect(row('chat/mongo')).toContainText('Annotated pod')
    await expect(row('wiki-db')).toContainText('Labelled container')
    await expect(row('MariaDB on this host')).toContainText(
      'as root through /run/mysqld/mysqld.sock',
    )
    await expect(page.getByText('Dumped as root through /run/mysqld/mysqld.sock')).toBeVisible()
    await expect(row('vault/vaultwarden')).toContainText('/data/db.sqlite3')
    await expect(row('cache')).toContainText('instance')
    await expect(row('home-assistant-influx')).toContainText('homeassistant')
    await expect(row('SQLite on this host')).toContainText('/var/lib/app/app.db')
    await expect(page.getByText('1 file dumped as app')).toBeVisible()
  })

  test.describe('on a phone', () => {
    test.use({ viewport: { width: 390, height: 844 } })

    test('each source folds to its engine and switch', async ({ page }) => {
      await loginAsAdmin(page)
      await page.goto('/agents/db-server-01?tab=sources&section=databases')
      const row = page.locator('tbody tr', { hasText: 'shop/orders-db' })
      await expect(row.locator('.fold-preview')).toContainText('PostgreSQL')
      await expect(row.getByRole('switch', { name: 'Dump shop/orders-db' })).toBeVisible()

      const databases = row.locator('[data-label="Databases"]')
      await expect(databases).toBeHidden()
      await row.getByRole('button', { name: 'Details of shop/orders-db' }).click()
      await expect(databases).toBeVisible()
    })
  })

  // The form folds each place to a line; only what is turned on takes room.
  test('the settings form folds each place and opens the one turned on', async ({ page }) => {
    await loginAsAdmin(page)
    await page.goto('/agents/db-server-01?tab=sources&section=databases')
    await page.locator('.edit-block').getByRole('button', { name: 'Edit' }).click()

    const row = page
      .locator('.flush-row')
      .filter({ has: page.getByRole('switch', { name: 'Dump MySQL or MariaDB on this host' }) })
    const socket = page.locator('#db-host-mysql-socket')
    await expect(socket).toBeVisible()
    await row.locator('.disclosure-head').click()
    await expect(socket).toHaveCount(0)
    await expect(row.locator('.disclosure-preview')).toContainText('Dumped as root through')

    await row.getByRole('switch').click()
    await expect(row.locator('.disclosure-preview')).toHaveText('Off')
    await row.getByRole('switch').click()
    await expect(socket).toHaveValue('/run/mysqld/mysqld.sock')
    await page.getByRole('button', { name: 'Cancel' }).click()
    await expect(socket).toHaveCount(0)
  })
})
