// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { ScheduleTemplate } from '../types/generated'

/** Two templates as the server sends them: one plain, one that counts on dumps. */
export const WEB_TEMPLATE: ScheduleTemplate = {
  id: 'web_server',
  name: 'Web server',
  description: 'The websites.',
  backup_sources: ['/etc', '/var/www'],
  exclude_patterns_raw: '# Caches\n*/wp-content/cache',
  live_database_excludes: [],
  database_backup_enabled: false,
  cron_expression: '0 1 * * *',
  missed_backup_threshold: 5,
  keep_hourly: 0,
  keep_daily: 7,
  keep_weekly: 4,
  keep_monthly: 6,
  keep_yearly: 0,
  notes: ['/etc holds private keys.'],
}

export const DATABASE_TEMPLATE: ScheduleTemplate = {
  ...WEB_TEMPLATE,
  id: 'database_host',
  name: 'Database host',
  description: 'The databases.',
  backup_sources: ['/etc'],
  exclude_patterns_raw: '# Live files\n/var/lib/mysql\n/var/lib/mongodb',
  live_database_excludes: ['/var/lib/mysql', '/var/lib/mongodb'],
  database_backup_enabled: true,
  cron_expression: '30 1 * * *',
  keep_daily: 14,
}
