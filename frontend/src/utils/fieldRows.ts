// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/** Rows for a text field that shows everything typed in it, up to a screenful. */
export function fieldRows(text: string): number {
  return Math.min(Math.max(text.split('\n').length, 2), 20)
}
