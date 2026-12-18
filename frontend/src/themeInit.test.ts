// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import vm from 'node:vm'
import { describe, expect, it } from 'vitest'

const themeInit = readFileSync(resolve(__dirname, '../public/theme-init.js'), 'utf-8')
const indexHtml = readFileSync(resolve(__dirname, '../index.html'), 'utf-8')

/** Runs theme-init.js against a stored theme and a system preference. */
function classesAfterInit(stored: string | null, systemDark: boolean): string[] {
  const classes: string[] = []
  vm.runInContext(
    themeInit,
    vm.createContext({
      localStorage: { getItem: (): string | null => stored },
      window: { matchMedia: (): { matches: boolean } => ({ matches: systemDark }) },
      document: { documentElement: { classList: { add: (c: string): number => classes.push(c) } } },
    }),
  )
  return classes
}

describe('index.html under the strict CSP', () => {
  it('has no inline script: every script is a file from this origin', () => {
    const scripts = [...indexHtml.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)]
    expect(scripts.length).toBeGreaterThan(0)
    for (const [, attributes, body] of scripts) {
      expect(attributes).toMatch(/\ssrc="\/[^/]/)
      expect(body?.trim()).toBe('')
    }
  })

  it('loads the theme script in the head, before the app', () => {
    const head = indexHtml.slice(0, indexHtml.indexOf('</head>'))
    expect(head).toContain('<script src="/theme-init.js"></script>')
  })
})

describe('theme-init.js', () => {
  it('applies the dark class for a stored dark theme', () => {
    expect(classesAfterInit('dark', false)).toEqual(['dark'])
  })

  it('follows a dark system preference when nothing is stored', () => {
    expect(classesAfterInit(null, true)).toEqual(['dark'])
  })

  it('leaves the page light for a stored light theme on a dark system', () => {
    expect(classesAfterInit('light', true)).toEqual([])
  })

  it('leaves the page light with nothing stored on a light system', () => {
    expect(classesAfterInit(null, false)).toEqual([])
  })
})
