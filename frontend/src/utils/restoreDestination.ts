// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/**
 * Where a restore writes on the agent: back where every path was backed up
 * from, or under one folder, each path keeping its full archive path inside it
 * (`etc/nginx/nginx.conf` restored into `/srv/restore` lands at
 * `/srv/restore/etc/nginx/nginx.conf`).
 */
export type RestoreLocation = { kind: 'original' } | { kind: 'folder'; path: string }

/** The `target_path` the restore request takes: `/` means the original locations. */
export function targetPath(location: RestoreLocation): string {
  return location.kind === 'original' ? '/' : location.path
}

/** A path segment that names a directory, or one of the two that move relative to it. */
function segmentKind(segment: string): 'self' | 'parent' | 'name' {
  if (segment === '.') return 'self'
  if (segment === '..') return 'parent'
  return 'name'
}

/**
 * Why `input` is not a usable folder, or null when it is. The agent runs borg
 * in this directory, so it has to be an absolute path that cannot climb out
 * of itself; `/` itself is what "original locations" already means. On a
 * `windows` host it lies on a drive.
 */
export function folderError(input: string, windows = false): string | null {
  const path = input.trim()
  if (path === '') return 'Enter the folder to restore into.'
  if (windows && !/^[a-z]:[\\/]/i.test(path)) {
    return 'Use an absolute path, starting with a drive such as C:\\.'
  }
  if (!windows && !path.startsWith('/')) return 'Use an absolute path, starting with /.'
  const isControl = (ch: string): boolean => ch.charCodeAt(0) < 0x20 || ch.charCodeAt(0) === 0x7f
  if ([...path].some(isControl)) return 'The path contains a control character.'
  if (path.split(windows ? /[\\/]/ : '/').some((segment) => segmentKind(segment) !== 'name')) {
    return 'The path must not contain . or .. segments.'
  }
  const folder = withoutTrailingSlash(path, windows)
  if (windows && folder.length === 2) return 'Name a folder on the drive, such as C:\\restore.'
  if (folder === '') return 'Choose "Original paths" to restore to /.'
  return null
}

/** `folder` as the restore request takes it. */
export function withoutTrailingSlash(folder: string, windows = false): string {
  return folder.replace(windows ? /[\\/]+$/ : /\/+$/, '')
}

/**
 * The first of `paths` that no drive letter starts, if any. borg for Windows
 * archives `C:\Users` as `C/Users`; a Windows agent refuses to restore anything
 * else to its original path, as it cannot tell where that was.
 */
export function pathWithoutDrive(paths: readonly string[]): string | null {
  return paths.find((path) => !/^\/*[a-z](\/|$)/i.test(path)) ?? null
}

/** Where `archivePath` ends up on the agent, for the preview. */
export function destinationOf(
  archivePath: string,
  location: RestoreLocation,
  windows = false,
): string {
  const relative = archivePath.replace(/^\/+/, '')
  if (windows) {
    const names = relative.replaceAll('/', '\\')
    if (location.kind === 'folder') return `${withoutTrailingSlash(location.path, true)}\\${names}`
    return `${names.charAt(0).toUpperCase()}:\\${names.slice(2)}`
  }
  if (location.kind === 'original') return `/${relative}`
  return `${location.path.replace(/\/+$/, '')}/${relative}`
}

/**
 * The folder a restore onto a host whose policy allows only staging starts
 * with: one per archive under the staging directory, so two restores do not
 * mix their files. An archive name is one path segment already; a slash or a
 * dot-only name is defused all the same.
 */
export function stagingFolder(
  stagingDir: string,
  archiveName: string,
  now: Date = new Date(),
): string {
  const name = archiveName.replace(/\//g, '-').trim()
  const segment = name === '' || /^\.+$/.test(name) ? now.toISOString().replace(/[:.]/g, '-') : name
  return `${stagingDir}/${segment}`
}
