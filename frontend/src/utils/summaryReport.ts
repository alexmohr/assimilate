// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  ChannelType,
  ReportFrequency,
  ReportWeekday,
  SummaryReportSettings,
} from '../types/generated'

/** How often a report can be sent, and how the picker names it. */
export const REPORT_FREQUENCIES: readonly { value: ReportFrequency; label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'daily', label: 'Daily' },
  { value: 'weekly', label: 'Weekly' },
]

export const REPORT_WEEKDAYS: readonly { value: ReportWeekday; label: string }[] = [
  { value: 'monday', label: 'Monday' },
  { value: 'tuesday', label: 'Tuesday' },
  { value: 'wednesday', label: 'Wednesday' },
  { value: 'thursday', label: 'Thursday' },
  { value: 'friday', label: 'Friday' },
  { value: 'saturday', label: 'Saturday' },
  { value: 'sunday', label: 'Sunday' },
]

/**
 * Whether a channel's messages are long enough for a report. Mirrors
 * `ChannelType::carries_reports` on the server, which refuses the others.
 */
export function carriesReports(type: ChannelType): boolean {
  return type !== 'web_push' && type !== 'pushover'
}

/** "Off", "Daily at 07:00" or "Weekly on Monday at 07:00". */
export function reportScheduleLabel(settings: SummaryReportSettings): string {
  switch (settings.frequency) {
    case 'off':
      return 'Off'
    case 'daily':
      return `Daily at ${settings.time}`
    case 'weekly': {
      const day = REPORT_WEEKDAYS.find((d) => d.value === settings.weekday)
      return `Weekly on ${day?.label ?? settings.weekday} at ${settings.time}`
    }
  }
}
