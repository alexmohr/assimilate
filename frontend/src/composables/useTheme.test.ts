// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { UserPreferences } from '../types/generated'
import type { useTheme } from './useTheme'

const getPreferences = vi.fn<() => Promise<UserPreferences>>()

vi.mock('../api/auth', () => ({
  getPreferences: (): Promise<UserPreferences> => getPreferences(),
  updatePreferences: vi.fn().mockResolvedValue(undefined),
}))

// The theme lives in module state, so each test loads a fresh copy of the
// module with nothing stored.
async function loadTheme(): Promise<ReturnType<typeof useTheme>> {
  vi.resetModules()
  const module = await import('./useTheme')
  return module.useTheme()
}

describe('useTheme loadFromBackend', () => {
  beforeEach(() => {
    localStorage.clear()
    document.documentElement.classList.remove(
      'dark',
      'theme-charcoal',
      'theme-warm',
      'theme-borg-dark',
      'theme-borg-light',
    )
    getPreferences.mockReset()
  })

  it('applies a theme stored in the backend preferences', async () => {
    getPreferences.mockResolvedValue({ theme: 'dark' })
    const { theme, loadFromBackend } = await loadTheme()

    await loadFromBackend()

    expect(theme.value).toBe('dark')
    expect(document.documentElement.classList.contains('dark')).toBe(true)
  })

  it.each([
    ['dark', ['dark'], ['theme-charcoal', 'theme-warm']],
    ['charcoal', ['dark', 'theme-charcoal'], ['theme-warm']],
    ['warm', ['dark', 'theme-warm'], ['theme-charcoal']],
    ['light', [], ['dark', 'theme-charcoal', 'theme-warm']],
    ['borg-dark', ['dark', 'theme-borg-dark'], ['theme-borg-light', 'theme-charcoal']],
    ['borg-light', ['theme-borg-light'], ['dark', 'theme-borg-dark']],
  ] as const)('sets exactly the classes of the %s theme', async (name, present, absent) => {
    getPreferences.mockResolvedValue({ theme: name })
    const { theme, loadFromBackend } = await loadTheme()

    await loadFromBackend()

    expect(theme.value).toBe(name)
    const classes = document.documentElement.classList
    for (const cls of present) expect(classes.contains(cls), cls).toBe(true)
    for (const cls of absent) expect(classes.contains(cls), cls).toBe(false)
  })

  it('drops the previous theme class when switching themes', async () => {
    const { setTheme } = await loadTheme()

    setTheme('charcoal')
    setTheme('warm')

    const classes = document.documentElement.classList
    expect(classes.contains('theme-warm')).toBe(true)
    expect(classes.contains('theme-charcoal')).toBe(false)
  })

  it('leaves the dark class behind when switching from Borg dark to Borg light', async () => {
    const { setTheme } = await loadTheme()

    setTheme('borg-dark')
    setTheme('borg-light')

    const classes = document.documentElement.classList
    expect(classes.contains('theme-borg-light')).toBe(true)
    expect(classes.contains('theme-borg-dark')).toBe(false)
    expect(classes.contains('dark')).toBe(false)
  })

  it('restores a stored Borg light theme on load, without the dark class', async () => {
    localStorage.setItem('theme', 'borg-light')
    const { theme } = await loadTheme()

    expect(theme.value).toBe('borg-light')
    expect(document.documentElement.classList.contains('theme-borg-light')).toBe(true)
    expect(document.documentElement.classList.contains('dark')).toBe(false)
  })

  it('restores a stored Borg theme on load', async () => {
    localStorage.setItem('theme', 'borg-dark')
    const { theme } = await loadTheme()

    expect(theme.value).toBe('borg-dark')
    expect(document.documentElement.classList.contains('theme-borg-dark')).toBe(true)
  })

  it('keeps the current theme when the backend has none stored', async () => {
    getPreferences.mockResolvedValue({})
    const { theme, loadFromBackend } = await loadTheme()

    await loadFromBackend()

    expect(theme.value).toBe('auto')
  })

  it('keeps the current theme when the preferences cannot be loaded', async () => {
    getPreferences.mockRejectedValue(new Error('offline'))
    const { theme, loadFromBackend } = await loadTheme()

    await loadFromBackend()

    expect(theme.value).toBe('auto')
  })
})

describe('useTheme saving', () => {
  beforeEach(() => {
    localStorage.clear()
    document.documentElement.classList.remove(
      'dark',
      'theme-charcoal',
      'theme-warm',
      'theme-borg-dark',
      'theme-borg-light',
    )
    getPreferences.mockReset()
  })

  async function savedThemes(): Promise<ReturnType<typeof vi.fn>> {
    const auth = await import('../api/auth')
    return vi.mocked(auth.updatePreferences)
  }

  it('keeps a choice the server has not saved yet over the older one it holds', async () => {
    // The page reloaded before the save of "warm" landed: the server still says charcoal.
    localStorage.setItem('theme', 'warm')
    localStorage.setItem('theme-pending-sync', 'warm')
    getPreferences.mockResolvedValue({ theme: 'charcoal' })
    const { theme, loadFromBackend } = await loadTheme()
    const update = await savedThemes()

    await loadFromBackend()

    expect(theme.value).toBe('warm')
    expect(document.documentElement.classList.contains('theme-warm')).toBe(true)
    expect(document.documentElement.classList.contains('theme-charcoal')).toBe(false)
    expect(update).toHaveBeenLastCalledWith('warm')
    expect(localStorage.getItem('theme-pending-sync')).toBeNull()
  })

  it('stops waiting once the server holds the choice', async () => {
    localStorage.setItem('theme', 'warm')
    localStorage.setItem('theme-pending-sync', 'warm')
    getPreferences.mockResolvedValue({ theme: 'warm' })
    const { loadFromBackend } = await loadTheme()
    const update = await savedThemes()

    await loadFromBackend()

    expect(update).not.toHaveBeenCalled()
    expect(localStorage.getItem('theme-pending-sync')).toBeNull()
  })

  it('saves choices in the order they were made and clears the pending one', async () => {
    const { setTheme } = await loadTheme()
    const update = await savedThemes()
    const order: string[] = []
    let releaseFirst = (): void => {}
    update
      .mockImplementationOnce(
        async (t: string) =>
          new Promise<void>((resolve) => {
            releaseFirst = (): void => {
              order.push(t)
              resolve()
            }
          }),
      )
      .mockImplementation(async (t: string) => {
        order.push(t)
      })

    setTheme('charcoal')
    await vi.waitFor(() => expect(update).toHaveBeenCalledTimes(1))
    setTheme('warm')
    await Promise.resolve()
    // The second save waits for the first, so it cannot overtake it.
    expect(update).toHaveBeenCalledTimes(1)
    expect(localStorage.getItem('theme-pending-sync')).toBe('warm')

    releaseFirst()
    await vi.waitFor(() => expect(order).toEqual(['charcoal', 'warm']))
    await vi.waitFor(() => expect(localStorage.getItem('theme-pending-sync')).toBeNull())
  })

  it('keeps a choice pending while its save fails', async () => {
    const { setTheme } = await loadTheme()
    const update = await savedThemes()
    update.mockRejectedValue(new Error('offline'))

    setTheme('warm')

    await vi.waitFor(() => expect(update).toHaveBeenCalledWith('warm'))
    await Promise.resolve()
    expect(localStorage.getItem('theme-pending-sync')).toBe('warm')
  })
})
