// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { apiClient } from './client'
import type {
  ArchiveDatabaseDump,
  ArchiveDatabasesResponse,
  ArchiveEntryResponse,
  ArchiveGrowthResponse,
  ArchiveIndexStatusResponse,
  ArchiveTreeSearchResponse,
  ArchiveTreeTotalsResponse,
  ContentsResponse,
  CrossSearchResponse,
  DatabaseRestoreTarget,
  DeleteArchiveResponse,
  DiffResponse,
  FileDiffResponse,
  FileHistoryIndexResponse,
  FileHistoryResponse,
  RestoreRun,
} from '../types/generated'

// The `/repos/:id/archives/:archive/search` endpoint (single-archive search)
// serializes its own local response type, distinct from - and not matching
// the field names of - the generated `SearchResponse`/`SearchEntry` (those
// are derived from an unrelated shared type whose `entry_type` field isn't
// renamed to `type` on the wire). Defined locally here to match the real
// response shape.
export interface ArchiveSearchEntry {
  path: string
  size: number
  mtime: string
  type: string
}

export interface ArchiveSearchResponse {
  items: ArchiveSearchEntry[]
  total_matched: number
  limit: number
  offset: number
  /** borg had more matches than the server reads from one archive; `total_matched` counts the ones read. */
  truncated: boolean
}

export async function listRepoArchives(repoId: number): Promise<ArchiveEntryResponse[]> {
  const response = await apiClient.get<ArchiveEntryResponse[]>(`/repos/${repoId}/archives`)
  return response.data
}

export async function getArchiveIndexStatus(
  repoId: number,
  archiveName: string,
): Promise<ArchiveIndexStatusResponse> {
  const response = await apiClient.get<ArchiveIndexStatusResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/index-status`,
  )
  return response.data
}

export interface GetArchiveContentsOptions {
  path?: string
  /** Most entries to return; the server's default is 1000. */
  limit?: number
  /** Entries of the directory to skip, to read the ones after them. */
  offset?: number
}

export async function getArchiveContents(
  repoId: number,
  archiveName: string,
  options: GetArchiveContentsOptions = {},
): Promise<ContentsResponse> {
  const params: Record<string, string | number> = {}
  if (options.path) params.path = options.path
  if (options.limit !== undefined) params.limit = options.limit
  if (options.offset !== undefined) params.offset = options.offset
  const response = await apiClient.get<ContentsResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/contents`,
    { params },
  )
  return response.data
}

/** Which entries a tree search keeps; an unset field does not narrow it. */
export interface ArchiveTreeSearchOptions {
  /** Text the path must contain, ignoring case. */
  query?: string
  kind?: 'file' | 'dir'
  minSize?: number
  maxSize?: number
  /** `YYYY-MM-DD`, inclusive. */
  modifiedFrom?: string
  /** `YYYY-MM-DD`, inclusive. */
  modifiedTo?: string
  limit?: number
}

/** Searches the archive's content index, across the whole archive. */
export async function searchArchiveTree(
  repoId: number,
  archiveName: string,
  options: ArchiveTreeSearchOptions,
  signal?: AbortSignal,
): Promise<ArchiveTreeSearchResponse> {
  const response = await apiClient.get<ArchiveTreeSearchResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/tree-search`,
    {
      params: {
        q: options.query,
        kind: options.kind,
        min_size: options.minSize,
        max_size: options.maxSize,
        modified_from: options.modifiedFrom,
        modified_to: options.modifiedTo,
        limit: options.limit,
      },
      signal,
    },
  )
  return response.data
}

/** Counts the files and bytes at or under each path, from the content index. */
export async function getArchiveTreeTotals(
  repoId: number,
  archiveName: string,
  paths: readonly string[],
): Promise<ArchiveTreeTotalsResponse> {
  const response = await apiClient.post<ArchiveTreeTotalsResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/tree-totals`,
    { paths },
  )
  return response.data
}

export interface SearchArchiveOptions {
  pattern: string
  limit?: number
  offset?: number
}

export async function searchArchive(
  repoId: number,
  archiveName: string,
  options: SearchArchiveOptions,
): Promise<ArchiveSearchResponse> {
  const response = await apiClient.get<ArchiveSearchResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/search`,
    { params: { pattern: options.pattern, limit: options.limit, offset: options.offset } },
  )
  return response.data
}

export interface SearchAcrossArchivesOptions {
  pattern: string
  maxArchives?: number
}

export async function searchAcrossArchives(
  repoId: number,
  options: SearchAcrossArchivesOptions,
): Promise<CrossSearchResponse> {
  const response = await apiClient.get<CrossSearchResponse>(`/repos/${repoId}/search`, {
    params: { pattern: options.pattern, max_archives: options.maxArchives },
  })
  return response.data
}

export interface DiffArchivesOptions {
  archive1: string
  archive2: string
}

export async function diffArchives(
  repoId: number,
  options: DiffArchivesOptions,
): Promise<DiffResponse> {
  const response = await apiClient.get<DiffResponse>(`/repos/${repoId}/archives/diff`, {
    params: { archive1: options.archive1, archive2: options.archive2 },
  })
  return response.data
}

export interface DiffArchiveFileOptions {
  /** Path of the file within both archives. */
  path: string
  /** The older archive: the base whose lines the diff removes. */
  against: string
  /** Repository `against` is in, when it is not `repoId`. */
  againstRepoId?: number
  /** Every line of the file instead of only the changes. */
  wholeFile?: boolean
}

/** Compares one file of `archiveName` (the target) with the same path in `against`. */
export async function diffArchiveFile(
  repoId: number,
  archiveName: string,
  options: DiffArchiveFileOptions,
): Promise<FileDiffResponse> {
  const response = await apiClient.get<FileDiffResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/file-diff`,
    {
      params: {
        path: options.path,
        against: options.against,
        against_repo_id: options.againstRepoId,
        whole_file: options.wholeFile === true ? true : undefined,
      },
    },
  )
  return response.data
}

/**
 * Compares one file of `archiveName` (the base) with the same file as it is
 * now on the host that wrote the archive, read through its agent.
 */
export async function diffArchiveFileWithLive(
  repoId: number,
  archiveName: string,
  options: { path: string; wholeFile?: boolean },
): Promise<FileDiffResponse> {
  const response = await apiClient.get<FileDiffResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/file-diff-live`,
    {
      params: {
        path: options.path,
        whole_file: options.wholeFile === true ? true : undefined,
      },
    },
  )
  return response.data
}

/** Every version of `path` across the archives the host of `archiveName` wrote. */
export async function getFileHistory(
  repoId: number,
  archiveName: string,
  path: string,
): Promise<FileHistoryResponse> {
  const response = await apiClient.get<FileHistoryResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/file-history`,
    { params: { path } },
  )
  return response.data
}

/** Starts indexing the archives a file history could not look into yet. */
export async function indexFileHistory(
  repoId: number,
  archiveName: string,
): Promise<FileHistoryIndexResponse> {
  const response = await apiClient.post<FileHistoryIndexResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/file-history/index`,
  )
  return response.data
}

export async function downloadArchiveFiles(
  repoId: number,
  archiveName: string,
  paths: string[],
  signal?: AbortSignal,
): Promise<Blob> {
  const response = await apiClient.post<Blob>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/download`,
    { paths },
    { responseType: 'blob', signal },
  )
  return response.data
}

export interface RestoreArchiveFilesRequest {
  paths: string[]
  /** `/` restores every path to where it was backed up from. */
  target_path: string
  hostname: string
  /** Names the agent when its hostname is shared by more than one. */
  domain?: string | null
}

/**
 * Records a restore onto an agent and returns it. The restore runs in the
 * background: it goes to the agent at once if it is connected, otherwise
 * when it next connects. Follow it with `useRestoreRun`.
 */
export async function restoreArchiveFiles(
  repoId: number,
  archiveName: string,
  data: RestoreArchiveFilesRequest,
): Promise<RestoreRun> {
  const response = await apiClient.post<RestoreRun>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/restore`,
    data,
  )
  return response.data
}

/** The database dumps an archive holds, in the order its manifests list them. */
export async function listArchiveDatabases(
  repoId: number,
  archiveName: string,
): Promise<ArchiveDatabaseDump[]> {
  const response = await apiClient.get<ArchiveDatabasesResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/databases`,
  )
  return response.data.dumps
}

export interface RestoreArchiveDatabaseRequest {
  /** The dump's path in the archive, as the dump listing names it. */
  archive_path: string
  target: DatabaseRestoreTarget
  /** The agent that runs the restore. */
  hostname: string
  /** Tells apart agents sharing `hostname`; null when none needs telling apart. */
  domain: string | null
}

/**
 * Records a restore of one database dump and returns it. Like a file
 * restore it runs in the background; follow it with `useRestoreRun`.
 */
export async function restoreArchiveDatabase(
  repoId: number,
  archiveName: string,
  data: RestoreArchiveDatabaseRequest,
): Promise<RestoreRun> {
  const response = await apiClient.post<RestoreRun>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/databases/restore`,
    data,
  )
  return response.data
}

/**
 * Where an archive's deduplicated size sits. The first call starts working it
 * out in the background; poll until the status is `done` or `failed`.
 */
export async function getArchiveGrowth(
  repoId: number,
  archiveName: string,
): Promise<ArchiveGrowthResponse> {
  const response = await apiClient.get<ArchiveGrowthResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/growth`,
  )
  return response.data
}

/** Works an archive's breakdown out again, against the repository as it is now. */
export async function recomputeArchiveGrowth(
  repoId: number,
  archiveName: string,
): Promise<ArchiveGrowthResponse> {
  const response = await apiClient.post<ArchiveGrowthResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/growth`,
  )
  return response.data
}

export async function deleteArchive(
  repoId: number,
  archiveName: string,
): Promise<DeleteArchiveResponse> {
  const response = await apiClient.delete<DeleteArchiveResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}`,
  )
  return response.data
}

/** Deletes an archive even if borg cannot read its item metadata (admins only). */
export async function forceDeleteArchive(
  repoId: number,
  archiveName: string,
): Promise<DeleteArchiveResponse> {
  const response = await apiClient.delete<DeleteArchiveResponse>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}`,
    { params: { force: true } },
  )
  return response.data
}

/**
 * One file of an archive as it was backed up, for showing it in the browser
 * (an image in a comparison). The server's `extract` streams the file itself,
 * typed by its extension, unlike a download, which is a tar of what is picked.
 */
export async function getArchiveFile(
  repoId: number,
  archiveName: string,
  path: string,
): Promise<Blob> {
  const response = await apiClient.get<Blob>(
    `/repos/${repoId}/archives/${encodeURIComponent(archiveName)}/extract`,
    { params: { path }, responseType: 'blob' },
  )
  return response.data
}
