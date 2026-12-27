// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { QuotaAction } from '../types/generated'

const BYTES_PER_GB = 1073741824

const QUOTA_ACTION_LABELS: Record<QuotaAction, string> = {
  notify_only: 'Notify only',
  block_backups: 'Block backups',
  disable_schedule: 'Disable schedule',
}

export function actionLabel(action: QuotaAction): string {
  return QUOTA_ACTION_LABELS[action]
}

export function bytesToGb(bytes: number): number {
  return Math.round((bytes / BYTES_PER_GB) * 100) / 100
}

export function gbToBytes(gb: number): number {
  return Math.round(gb * BYTES_PER_GB)
}

/** What a limit field of the quota form holds: `''` is what `v-model.number` gives for an empty one. */
export type LimitInput = number | ''

/** A limit that is not set is an empty field. */
export function limitToInput(bytes: number | null): LimitInput {
  return bytes === null ? '' : bytesToGb(bytes)
}

/**
 * The limits a quota form saves, `null` for one that is not set: an empty
 * field or 0. 0 bytes would be a limit every repository is over at once.
 * One the form still shows as it is in `current` stays that exact number of
 * bytes, since the field holds it rounded, a very small one even as 0.
 */
export function limitsToBytes(
  warnGb: LimitInput,
  criticalGb: LimitInput,
  current: QuotaLimits | null,
): QuotaLimits {
  const limit = (gb: LimitInput, bytes: number | null): number | null => {
    if (bytes && gb === limitToInput(bytes)) return bytes
    return gb === '' || gb === 0 ? null : gbToBytes(gb)
  }
  return {
    warn_bytes: limit(warnGb, current?.warn_bytes ?? null),
    critical_bytes: limit(criticalGb, current?.critical_bytes ?? null),
  }
}

type QuotaLimits = Pick<QuotaThresholds, 'warn_bytes' | 'critical_bytes'>

/** Minimal shape shared by repo- and server-level quota thresholds. */
export interface QuotaThresholds {
  warn_bytes: number | null
  critical_bytes: number | null
  enabled: boolean
}

export type QuotaHealth = 'unconfigured' | 'ok' | 'warning' | 'critical'

/** Mirrors the server's `repository_quota_status`/`evaluate_thresholds` logic. */
export function quotaHealth(
  quota: QuotaThresholds | null | undefined,
  usageBytes: number,
): QuotaHealth {
  if (!quota || !quota.enabled) return 'unconfigured'
  if (quota.critical_bytes !== null && usageBytes >= quota.critical_bytes) return 'critical'
  if (quota.warn_bytes !== null && usageBytes >= quota.warn_bytes) return 'warning'
  return 'ok'
}

/** The effective ceiling used for a percentage/progress display: critical, falling back to warn. */
export function quotaCeiling(quota: QuotaThresholds | null | undefined): number | null {
  if (!quota) return null
  return quota.critical_bytes ?? quota.warn_bytes
}

/** The action that fires for the given health, or null when usage is within bounds. */
export function actionForHealth(
  health: QuotaHealth,
  warnAction: QuotaAction,
  criticalAction: QuotaAction,
): QuotaAction | null {
  if (health === 'critical') return criticalAction
  if (health === 'warning') return warnAction
  return null
}

/** Geometry for drawing one repo's slice inside a host-quota pool bar. */
export interface SliceGeometry {
  /** Left edge of this repo's slice, as a percentage of the box (0-100). */
  leftPercent: number
  /** Width of this repo's usage fill, as a percentage of the box (0-100), clipped to the box edge. */
  fillWidthPercent: number
}

/**
 * Computes the geometry for one repo's slice inside a host-quota pool bar, where every repo in
 * the group shares one scale (the host's quota ceiling) and is positioned by the cumulative bytes
 * of the repos before it. A repository's own quota is drawn on its own scale in its list row
 * (see `repoQuotaUse`), never in this shared bar, since mixing the two scales is confusing.
 */
export function computeSliceGeometry(params: {
  offsetBytes: number
  usageBytes: number
  boxMaxBytes: number
}): SliceGeometry {
  const { offsetBytes, usageBytes, boxMaxBytes } = params
  const safeBox = boxMaxBytes > 0 ? boxMaxBytes : 0
  const pct = (bytes: number): number =>
    safeBox > 0 ? Math.max(0, Math.min(100, (bytes / safeBox) * 100)) : 0

  const leftPercent = pct(offsetBytes)
  const fillWidthPercent = Math.max(0, pct(offsetBytes + usageBytes) - leftPercent)

  return { leftPercent, fillWidthPercent }
}
