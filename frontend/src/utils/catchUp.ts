// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/**
 * The server's bounds on the catch-up settings (`MAX_CATCH_UP_*` in the
 * availability and schedules APIs), so the fields refuse what a save would.
 */
export const MAX_RECHECK_MINUTES = 10_080
export const MAX_GIVE_UP_MINUTES = 43_200
export const MAX_MIN_LEAD_MINUTES = 10_080
