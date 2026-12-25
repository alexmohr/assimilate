// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/** One setting that is a length of time, and what it is set to. */
export interface NamedDuration {
  label: string
  /** "90 days", or null while what is typed cannot be saved. */
  text: string | null
}

/** A label inside a sentence: "Run timelines" after a comma is "run timelines". */
function inline(label: string): string {
  return label.charAt(0).toLowerCase() + label.slice(1)
}

/**
 * Several durations in one line, for while they are folded away. A length that
 * more than half of them share is said once, after the ones that differ. One
 * that cannot be saved is all it says, since its field and error are hidden.
 */
export function durationsPreview(durations: readonly NamedDuration[]): string {
  const invalid = durations.find(({ text }) => text === null)
  if (invalid) return `${invalid.label} needs a valid value`

  const shared = durations.find(
    ({ text }) =>
      durations.length > 2 &&
      durations.filter((other) => other.text === text).length > durations.length / 2,
  )?.text
  const parts = durations
    .filter(({ text }) => shared === undefined || text !== shared)
    .map(({ label, text }) => `${label} ${text}`)
  if (shared !== undefined) {
    parts.push(parts.length === 0 ? `Everything ${shared}` : `Everything else ${shared}`)
  }
  return parts.map((part, i) => (i === 0 ? part : inline(part))).join(', ')
}
