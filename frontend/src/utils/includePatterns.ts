// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { isWithin } from './hostPolicy'
import { parseLines, parsePatternLines } from './validation'

/** Borg's pattern styles that name a path as it is, without wildcards. */
const PLAIN_PATH_STYLE = /^p[pf]:/

/** An include pattern that no backup path leads to, so it keeps nothing. */
export interface UnreachedInclude {
  /** The line as it was typed. */
  pattern: string
  /** The path it names, where that can be a backup path; null for a wildcard. */
  path: string | null
}

/** The folders of an absolute path before its first wildcard. */
function fixedFolders(path: string): string {
  const parts = path.split('/')
  const wildcard = parts.findIndex((part) => /[*?[]/.test(part))
  return wildcard === -1 ? path : `${parts.slice(0, wildcard).join('/')}/`
}

/**
 * The include patterns outside every backup path. Borg reads only what the
 * backup paths lead to, so such a pattern does nothing, though it reads like
 * a way to add a folder. Only absolute paths are judged: a relative pattern or
 * a regular expression may match anywhere.
 */
export function unreachedIncludes(includes: string, paths: string): UnreachedInclude[] {
  const folders = parseLines(paths).map(fixedFolders)
  if (folders.length === 0 || folders.some((folder) => !folder.startsWith('/'))) return []
  // A pattern typed twice is one problem, with one way out of it.
  return [...new Set(parsePatternLines(includes))].flatMap((pattern) => {
    const path = pattern.replace(PLAIN_PATH_STYLE, '')
    if (!path.startsWith('/')) return []
    const fixed = fixedFolders(path)
    if (folders.some((folder) => isWithin(fixed, folder) || isWithin(folder, fixed))) return []
    return [{ pattern, path: fixed === path ? path : null }]
  })
}

/**
 * Turns an include pattern into a backup path: out of the one text, onto the
 * end of the other. Every copy of the line goes, since inside a backup path
 * none of them has anything left to keep.
 */
export function moveIncludeToPaths(
  include: { pattern: string; path: string },
  includes: string,
  paths: string,
): { includes: string; paths: string } {
  return {
    includes: includes
      .split('\n')
      .filter((line) => line.trim() !== include.pattern)
      .join('\n'),
    paths: `${paths.replace(/\s+$/, '')}\n${include.path}`,
  }
}
