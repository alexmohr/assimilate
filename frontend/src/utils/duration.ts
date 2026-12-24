// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/**
 * Minute-valued settings written and read in whichever unit they read
 * naturally in.
 *
 * Every catch-up field on a schedule is stored as a whole number of minutes,
 * because that is the finest thing any of them means. Nobody thinks in minutes
 * past the first hour, though: a nightly schedule's collision floor is "two
 * hours", and a weekly schedule's is "two days". Storing one unit and
 * displaying another is what these helpers are for.
 */

export const MINUTES_PER_HOUR = 60
export const MINUTES_PER_DAY = 1_440
export const MINUTES_PER_WEEK = 10_080

export type DurationUnit = 'minutes' | 'hours' | 'days' | 'weeks'

const MINUTES_IN: Record<DurationUnit, number> = {
  minutes: 1,
  hours: MINUTES_PER_HOUR,
  days: MINUTES_PER_DAY,
  weeks: MINUTES_PER_WEEK,
}

/** Every unit, in the finest-first order `naturalUnit`'s `allowed` takes. */
const FINEST_FIRST: readonly DurationUnit[] = ['minutes', 'hours', 'days', 'weeks']

/**
 * The coarsest of `allowed` (finest first) that `value` divides into exactly,
 * given how much of `value`'s own unit each one holds.
 */
function coarsestExactUnit<U extends string>(
  value: number,
  sizes: Record<U, number>,
  allowed: readonly U[],
): U | undefined {
  return allowed.filter((unit) => value >= sizes[unit] && value % sizes[unit] === 0).at(-1)
}

/**
 * The coarsest of `allowed` that `minutes` divides into exactly.
 *
 * 120 minutes reads as 2 hours, 4320 as 3 days, and 90 stays 90 minutes
 * because rendering it as 1.5 hours would invite a fractional edit that the
 * field then has to round back.
 *
 * `allowed` is finest first, and its first entry is the fallback for anything
 * that fits no unit cleanly - including zero, which divides into every unit
 * and would otherwise be displayed as "0 weeks".
 */
export function naturalUnit(minutes: number, allowed: readonly DurationUnit[]): DurationUnit {
  return coarsestExactUnit(minutes, MINUTES_IN, allowed) ?? allowed[0] ?? 'minutes'
}

/** How many whole `unit`s `minutes` is, unrounded. */
export function inUnit(minutes: number, unit: DurationUnit): number {
  return minutes / MINUTES_IN[unit]
}

/**
 * A minute count as prose - "2 hours", "3 days", "45 minutes".
 *
 * Singular where it should be: "1 day" rather than "1 days", which is the sort
 * of thing that makes a status line look machine-generated.
 */
export function humanizeMinutes(minutes: number): string {
  // Finest first, as naturalUnit expects: anything that fits no unit cleanly,
  // zero included, falls back to minutes rather than to "0 weeks".
  const unit = naturalUnit(minutes, FINEST_FIRST)
  const value = inUnit(minutes, unit)
  return `${value} ${timeUnitLabel(unit, value)}`
}

/** The units a system setting is typed in: `DurationUnit`'s, and one either side. */
export type TimeUnit = 'seconds' | DurationUnit | 'years'

/** A year is 365 days, as the server's own limits count it. */
export const SECONDS_IN: Record<TimeUnit, number> = {
  seconds: 1,
  minutes: 60,
  hours: 60 * MINUTES_PER_HOUR,
  days: 60 * MINUTES_PER_DAY,
  weeks: 60 * MINUTES_PER_WEEK,
  years: 60 * MINUTES_PER_DAY * 365,
}

/**
 * The coarsest of `allowed` (finest first) that `seconds` divides into
 * exactly, or the finest when none does: `naturalUnit` for `TimeUnit`.
 */
export function naturalTimeUnit(
  seconds: number,
  allowed: readonly [TimeUnit, ...TimeUnit[]],
): TimeUnit {
  return coarsestExactUnit(seconds, SECONDS_IN, allowed) ?? allowed[0]
}

/** `unit` as it reads after `amount`: "1 day", "2 days". */
export function timeUnitLabel(unit: TimeUnit, amount: number | null): string {
  return amount === 1 ? unit.slice(0, -1) : unit
}

/** `amount` of `from`, counted in `to`. */
export function convertTime(amount: number, from: TimeUnit, to: TimeUnit): number {
  return (amount * SECONDS_IN[from]) / SECONDS_IN[to]
}

/** `value` of `baseUnit`, in the coarsest of `units` (finest first) it fits exactly. */
export function durationIn(
  value: number,
  baseUnit: TimeUnit,
  units: readonly [TimeUnit, ...TimeUnit[]],
): { amount: number; unit: TimeUnit } {
  const unit = naturalTimeUnit(value * SECONDS_IN[baseUnit], units)
  return { amount: convertTime(value, baseUnit, unit), unit }
}

/** `value` of `baseUnit` as prose: "1 hour", "45 minutes". */
export function describeDuration(
  value: number,
  baseUnit: TimeUnit,
  units: readonly [TimeUnit, ...TimeUnit[]],
): string {
  const { amount, unit } = durationIn(value, baseUnit, units)
  return `${amount} ${timeUnitLabel(unit, amount)}`
}

/** The units a timeout stored in seconds is edited and shown in. */
export const TIMEOUT_UNITS = ['seconds', 'minutes', 'hours'] as const

/** A timeout stored in seconds, as its picker shows it: "4 minutes", "90 seconds". */
export function humanizeTimeout(seconds: number): string {
  return describeDuration(seconds, 'seconds', TIMEOUT_UNITS)
}
