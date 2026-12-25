// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { computed, toValue } from 'vue'
import type { ComputedRef, MaybeRefOrGetter } from 'vue'
import { listRestoreTests } from '../api/restoreTests'
import type { RestoreTestTarget } from '../types/generated'
import { inScope, type RestoreTestScope } from '../utils/restoreTest'
import { sharedList } from './sharedList'

const restoreTests = sharedList<RestoreTestTarget>('restore tests', () => listRestoreTests())

/** Keeps the restore tests current for whatever shows them. Called once, by the app. */
export const collectRestoreTests = restoreTests.collect

/**
 * The restore tests of a schedule, host or repository: empty until loaded, and
 * where nothing is tested. Must be called during a component's setup.
 */
export function useRestoreTests(
  scope: MaybeRefOrGetter<RestoreTestScope>,
): ComputedRef<RestoreTestTarget[]> {
  const all = restoreTests.use()
  return computed(() => all.value.filter((target) => inScope(target, toValue(scope))))
}
