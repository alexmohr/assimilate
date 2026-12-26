// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { ref, watch } from 'vue'
import { getPreferences, updatePreferences } from '../api/auth'
import { logger } from '../utils/logger'
import { readStorage, removeStorage, writeStorage } from '../utils/storage'
import type { Theme } from '../types/generated'

export type { Theme }
type ResolvedTheme = Exclude<Theme, 'auto'>

const STORAGE_KEY = 'theme'
/**
 * The theme chosen here that the server has not confirmed saving yet. A reload
 * right after a choice can read the preferences before the save lands; this
 * keeps the choice from being overwritten by the older one stored there.
 */
const PENDING_KEY = 'theme-pending-sync'

function getSystemPreference(): ResolvedTheme {
  if (window.matchMedia('(prefers-color-scheme: dark)').matches) {
    return 'dark'
  }
  return 'light'
}

function isTheme(v: string): v is Theme {
  return (
    v === 'light' ||
    v === 'dark' ||
    v === 'charcoal' ||
    v === 'warm' ||
    v === 'borg-dark' ||
    v === 'borg-light' ||
    v === 'auto'
  )
}

function getStoredTheme(): Theme | null {
  const stored = readStorage(STORAGE_KEY)
  return stored !== undefined && isTheme(stored) ? stored : null
}

/** The theme still waiting to be saved on the server, if any. */
function getPendingTheme(): Theme | null {
  const pending = readStorage(PENDING_KEY)
  return pending !== undefined && isTheme(pending) ? pending : null
}

function resolveTheme(t: Theme): ResolvedTheme {
  if (t === 'auto') {
    return getSystemPreference()
  }
  return t
}

/** Whether each theme is a dark one; the dark ones all carry the `dark` class. */
const THEME_IS_DARK: Record<ResolvedTheme, boolean> = {
  light: false,
  dark: true,
  charcoal: true,
  warm: true,
  'borg-dark': true,
  'borg-light': false,
}

/** The class a theme adds of its own; the plain light and dark themes have none. */
const THEME_CLASS: Record<ResolvedTheme, string | null> = {
  light: null,
  dark: null,
  charcoal: 'theme-charcoal',
  warm: 'theme-warm',
  'borg-dark': 'theme-borg-dark',
  'borg-light': 'theme-borg-light',
}

function applyTheme(t: ResolvedTheme): void {
  const html = document.documentElement
  html.classList.toggle('dark', THEME_IS_DARK[t])
  for (const cls of Object.values(THEME_CLASS)) {
    if (cls !== null) html.classList.toggle(cls, cls === THEME_CLASS[t])
  }
}

const theme = ref<Theme>(getStoredTheme() ?? 'auto')
applyTheme(resolveTheme(theme.value))

const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)')
mediaQuery.addEventListener('change', () => {
  if (theme.value === 'auto') {
    applyTheme(getSystemPreference())
  }
})

let syncing = false

/** The save in flight, so saves reach the server in the order they were made. */
let saving: Promise<void> = Promise.resolve()

async function saveTheme(t: Theme): Promise<void> {
  try {
    await updatePreferences(t)
    // A newer choice made while this one was saving stays pending.
    if (getPendingTheme() === t) removeStorage(PENDING_KEY)
  } catch (e: unknown) {
    logger.debug('theme sync failed', e)
  }
}

function syncToBackend(t: Theme): Promise<void> {
  saving = saving.then(() => saveTheme(t))
  return saving
}

watch(theme, (val) => {
  if (!syncing) {
    syncToBackend(val).catch(logger.debug)
  }
})

export function useTheme(): {
  theme: typeof theme
  setTheme: (t: Theme) => void
  loadFromBackend: () => Promise<void>
} {
  function setTheme(t: Theme): void {
    // Only a change is saved (by the watcher), so only a change is pending.
    if (theme.value !== t) writeStorage(PENDING_KEY, t)
    theme.value = t
    writeStorage(STORAGE_KEY, t)
    applyTheme(resolveTheme(t))
  }

  async function loadFromBackend(): Promise<void> {
    try {
      const backendTheme = (await getPreferences()).theme
      // A choice the server has not saved yet is newer than what it holds:
      // keep it, and save it again in case the first attempt never landed.
      const pending = getPendingTheme()
      if (pending !== null) {
        if (pending !== backendTheme) await syncToBackend(pending)
        else removeStorage(PENDING_KEY)
        return
      }
      if (backendTheme !== undefined) {
        syncing = true
        theme.value = backendTheme
        writeStorage(STORAGE_KEY, backendTheme)
        applyTheme(resolveTheme(backendTheme))
        syncing = false
      }
    } catch (e: unknown) {
      logger.debug('loadFromBackend: preferences fetch failed', e)
    }
  }

  return { theme, setTheme, loadFromBackend }
}
