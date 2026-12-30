// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { DOCS_TARGETS, PROVIDER_DOCS, docsUrl, type DocsTopic } from './docs'

const DOCS_DIR = resolve(process.cwd(), '..', 'docs')

/** The anchor MkDocs gives a heading (Python-Markdown's `toc` slugify). */
function slugify(heading: string): string {
  return heading
    .replace(/[^\w\s-]/g, '')
    .trim()
    .toLowerCase()
    .replace(/[-\s]+/g, '-')
}

/** The headings of a page, without the `#` comments inside its code blocks. */
function headings(page: string): { level: number; text: string }[] {
  const source = readFileSync(resolve(DOCS_DIR, `${page}.md`), 'utf-8').replace(
    /^ *```[\s\S]*?^ *```/gm,
    '',
  )
  return [...source.matchAll(/^(#{1,6}) (.+)$/gm)].map((m) => ({
    level: m[1].length,
    text: m[2].trim(),
  }))
}

describe('docsUrl', () => {
  it('links to the top of a page', () => {
    expect(docsUrl('repositories')).toBe('/docs/repositories/')
  })

  it('links to a section of a page', () => {
    expect(docsUrl('providerBorgbase')).toBe('/docs/provider-guides/#borgbase')
  })

  it('has a guide for every provider', () => {
    expect(Object.values(PROVIDER_DOCS).map(docsUrl)).toEqual([
      '/docs/provider-guides/#self-hosted-repository-host',
      '/docs/provider-guides/#hetzner-storage-box',
      '/docs/provider-guides/#rsyncnet',
      '/docs/provider-guides/#borgbase',
    ])
  })
})

describe('documentation targets', () => {
  it.each(Object.keys(DOCS_TARGETS) as DocsTopic[])('%s exists in docs/', (topic) => {
    const target = DOCS_TARGETS[topic]
    const matching = headings(target.page).filter((h) => h.text === target.heading)

    // Exactly one: MkDocs numbers the anchor of a repeated heading.
    expect(matching).toHaveLength(1)
    if ('anchor' in target) {
      expect(target.anchor).toBe(slugify(target.heading))
    } else {
      expect(matching[0].level).toBe(1)
    }
  })
})
