// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { existsSync, readFileSync, readdirSync } from 'node:fs'
import path from 'node:path'
import type { Plugin } from 'vite'
import { LICENSES_FILE } from './src/utils/licensesFile'

/**
 * Where Vite's own `build.license` writes what it found: every npm package
 * with a module in the bundle. The plugin below turns it into LICENSES_FILE.
 */
export const VITE_LICENSES_FILE = 'third-party-licenses.json'

/**
 * Packages whose CSS ends up in the bundle. Vite only looks at JavaScript
 * modules, so it does not find these.
 */
export const STYLE_PACKAGES: readonly string[] = ['tailwindcss']

/** An entry of Vite's license list. `text` is missing if there is no file. */
export interface PackageLicense {
  name: string
  version: string
  identifier?: string
  text?: string
}

const RULE = '='.repeat(79)
const LICENSE_FILE_NAME = /^(licen[cs]e|copying)([.-].*)?$/i

/** The license entry of an installed package, read as Vite reads its own. */
export function installedPackage(name: string, nodeModules: string): PackageLicense {
  const directory = path.join(nodeModules, name)
  const manifest = JSON.parse(readFileSync(path.join(directory, 'package.json'), 'utf8')) as {
    version: string
    license?: string
  }
  const file = readdirSync(directory).find((entry) => LICENSE_FILE_NAME.test(entry))
  return {
    name,
    version: manifest.version,
    identifier: manifest.license,
    text: file && readFileSync(path.join(directory, file), 'utf8').trim(),
  }
}

/**
 * The notices some packages ship for code of others inside their own bundle,
 * as `<bundle>.LICENSE.txt` beside it (RapiDoc does).
 */
export function bundledNotices(moduleIds: Iterable<string>): string[] {
  return [...new Set([...moduleIds].map((id) => `${id.split('?')[0]}.LICENSE.txt`))]
    .filter((file) => path.isAbsolute(file) && existsSync(file))
    .map((file) => `Notices in ${path.basename(file)}\n\n${readFileSync(file, 'utf8').trim()}`)
}

/** The text of LICENSES_FILE. Throws if a package has no license or no text. */
export function renderNotices(
  packages: readonly PackageLicense[],
  notices: readonly string[],
): string {
  const incomplete = packages.filter(({ identifier, text }) => !identifier || !text)
  if (incomplete.length > 0) {
    const names = incomplete.map(({ name, version }) => `${name}@${version}`).join(', ')
    throw new Error(`These bundled packages ship no license or no license text: ${names}`)
  }
  // The server names no charset for a .txt file; the byte order mark tells the
  // browser that it is UTF-8.
  const header = `\ufeff${RULE}\nThird-party notices: web UI\n${RULE}

The web UI contains code of the packages below, under these licenses.`
  const entries = [...packages]
    .sort((a, b) => a.name.localeCompare(b.name, 'en'))
    .map(
      ({ name, version, identifier, text }) =>
        `${name} ${version}\nLicense: ${identifier}\n\n${text}`,
    )
  return `${[header, ...entries, ...notices].join(`\n\n${RULE}\n\n`)}\n`
}

/** Writes LICENSES_FILE into the build. Needs `build.license` to be set. */
export function thirdPartyLicenses(nodeModules: string): Plugin {
  return {
    name: 'assimilate:third-party-licenses',
    apply: 'build',
    generateBundle: {
      // After Vite's own license plugin, whose file this one replaces.
      order: 'post',
      handler(_options, bundle): void {
        const found = bundle[VITE_LICENSES_FILE]
        if (found?.type !== 'asset') {
          this.error(`Vite wrote no ${VITE_LICENSES_FILE}: is build.license set?`)
        }
        const packages = JSON.parse(String(found.source)) as PackageLicense[]
        const moduleIds = Object.values(bundle).flatMap((file) =>
          file.type === 'chunk' ? file.moduleIds : [],
        )
        delete bundle[VITE_LICENSES_FILE]
        this.emitFile({
          type: 'asset',
          fileName: LICENSES_FILE,
          source: renderNotices(
            [...packages, ...STYLE_PACKAGES.map((name) => installedPackage(name, nodeModules))],
            bundledNotices(moduleIds),
          ),
        })
      },
    },
  }
}
