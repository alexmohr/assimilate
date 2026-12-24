// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  STYLE_PACKAGES,
  VITE_LICENSES_FILE,
  bundledNotices,
  installedPackage,
  renderNotices,
  thirdPartyLicenses,
} from '../vite.licenses'
import { sourceFiles } from './test-utils/vueFiles'
import { LICENSES_FILE } from './utils/licensesFile'

const MIT = 'Permission is hereby granted'

let root: string

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'licenses-'))
})

afterEach(() => {
  rmSync(root, { recursive: true })
})

/** Installs a package below `root`, with the given files besides its manifest. */
function install(name: string, files: Record<string, string>): string {
  const directory = join(root, name)
  mkdirSync(directory, { recursive: true })
  writeFileSync(
    join(directory, 'package.json'),
    JSON.stringify({ name, version: '1.2.3', license: 'MIT' }),
  )
  for (const [file, text] of Object.entries(files)) writeFileSync(join(directory, file), text)
  return directory
}

interface EmittedFile {
  fileName: string
  source: string
}

/** Runs the plugin on a bundle the way the build does. */
function generate(bundle: Record<string, unknown>): EmittedFile {
  const emitFile = vi.fn<(file: EmittedFile) => void>()
  const error = (message: string): never => {
    throw new Error(message)
  }
  const { generateBundle } = thirdPartyLicenses(root) as unknown as {
    generateBundle: { handler: (options: unknown, bundle: unknown) => void }
  }
  generateBundle.handler.call({ emitFile, error }, {}, bundle)
  return emitFile.mock.calls[0][0]
}

describe('third-party notices of the web UI', () => {
  it('reads the license of an installed package', () => {
    install('styles', { 'index.css': '', LICENSE: `${MIT}\n` })
    install('bare', {})
    expect(installedPackage('styles', root)).toEqual({
      name: 'styles',
      version: '1.2.3',
      identifier: 'MIT',
      text: MIT,
    })
    expect(installedPackage('bare', root).text).toBeUndefined()
  })

  it('finds the notices a package ships beside its own bundle, once', () => {
    const directory = install('viewer', {
      'viewer.js': '',
      'viewer.js.LICENSE.txt': 'notices of lit',
      'other.js': '',
    })
    const viewer = join(directory, 'viewer.js')
    expect(
      bundledNotices([viewer, `${viewer}?commonjs`, join(directory, 'other.js'), '\0vite/helper']),
    ).toEqual(['Notices in viewer.js.LICENSE.txt\n\nnotices of lit'])
  })

  it('lists the packages by name with their license texts', () => {
    const text = renderNotices(
      [
        { name: 'vue', version: '3.0.0', identifier: 'MIT', text: MIT },
        { name: 'axios', version: '1.0.0', identifier: 'ISC', text: 'the ISC text' },
      ],
      ['notices of lit'],
    )
    expect(text).toContain('axios 1.0.0\nLicense: ISC\n\nthe ISC text\n')
    expect(text.indexOf('axios 1.0.0')).toBeLessThan(text.indexOf('vue 3.0.0'))
    expect(text.trimEnd().endsWith('notices of lit')).toBe(true)
    // Without it, browsers read a .txt file as Windows-1252.
    expect(text.startsWith('\ufeff')).toBe(true)
  })

  it('fails for every package without a license or a license text', () => {
    const complete = { name: 'vue', version: '3.0.0', identifier: 'MIT', text: MIT }
    expect(() =>
      renderNotices(
        [
          complete,
          { ...complete, name: 'no-text', text: undefined },
          { ...complete, name: 'no-license', identifier: undefined },
        ],
        [],
      ),
    ).toThrow('no license text: no-text@3.0.0, no-license@3.0.0')
  })

  it("replaces Vite's list with the notices file", () => {
    for (const name of STYLE_PACKAGES) install(name, { LICENSE: `${name}: ${MIT}` })
    const viewer = install('viewer', { 'v.js': '', 'v.js.LICENSE.txt': 'notices of lit' })
    const bundle: Record<string, unknown> = {
      [VITE_LICENSES_FILE]: {
        type: 'asset',
        source: JSON.stringify([
          { name: 'vue', version: '3.0.0', identifier: 'MIT', text: 'the Vue text' },
        ]),
      },
      'main.js': { type: 'chunk', moduleIds: [join(viewer, 'v.js')] },
    }

    const { fileName, source } = generate(bundle)

    expect(fileName).toBe(LICENSES_FILE)
    expect(Object.keys(bundle)).toEqual(['main.js'])
    for (const expected of ['vue 3.0.0', 'the Vue text', 'tailwindcss 1.2.3', 'notices of lit']) {
      expect(source).toContain(expected)
    }
  })

  it('fails when Vite wrote no list', () => {
    expect(() => generate({})).toThrow('is build.license set?')
  })

  it('names every package whose CSS the source imports', () => {
    const imported = sourceFiles(['.css', '.vue']).flatMap((file) =>
      [...readFileSync(file, 'utf8').matchAll(/@import\s+(?:url\()?['"]([^'"./][^'"]*)/g)].map(
        (match) => match[1],
      ),
    )
    expect([...new Set(imported)].sort()).toEqual([...STYLE_PACKAGES].sort())
  })

  it('names style packages that are installed with a license text', () => {
    for (const name of STYLE_PACKAGES) {
      expect(installedPackage(name, resolve(process.cwd(), 'node_modules')).text).toBeTruthy()
    }
  })
})
