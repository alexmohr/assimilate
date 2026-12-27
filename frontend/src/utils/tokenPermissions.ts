// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type {
  ApiTokenPermissions,
  RepoPermission,
  RolePermission,
  RoleResponse,
} from '../types/generated'

/** Every role permission the API has, in the order the roles page lists them. */
export const ROLE_PERMISSIONS: readonly { value: RolePermission; label: string }[] = [
  { value: 'create_agent', label: 'Create agent' },
  { value: 'delete_agent', label: 'Delete agent' },
  { value: 'delete_own_agent', label: 'Delete own agent' },
  { value: 'create_repo', label: 'Create repo' },
  { value: 'delete_repo', label: 'Delete repo (admin)' },
  { value: 'delete_own_repo', label: 'Delete own repo' },
  { value: 'create_schedule', label: 'Create schedule' },
  { value: 'delete_schedule', label: 'Delete schedule' },
  { value: 'delete_own_schedule', label: 'Delete own schedule' },
  { value: 'manage_tags', label: 'Manage tags' },
  { value: 'view_all_repos', label: 'View all repos' },
  { value: 'manage_tunnels', label: 'Manage tunnels' },
  { value: 'upgrade_agent', label: 'Upgrade agent' },
  { value: 'view_all_agents', label: 'View all agents' },
]

/** Every repository permission, in the order the permission grids list them. */
export const REPO_PERMISSIONS: readonly { value: RepoPermission; label: string }[] = [
  { value: 'view', label: 'View' },
  { value: 'backup', label: 'Backup' },
  { value: 'modify_schedules', label: 'Schedules' },
  { value: 'extract', label: 'Extract' },
  { value: 'delete', label: 'Delete archives' },
]

/**
 * The role permissions that reach past any list of repositories: the admin
 * permission, and those that see every repository or every agent. A token
 * limited to some repositories cannot hold them; the server refuses it too.
 */
export const SPANNING_ROLE_PERMISSIONS: readonly RolePermission[] = [
  'delete_repo',
  'view_all_repos',
  'view_all_agents',
  'upgrade_agent',
]

/**
 * The role permissions that change nothing: what they name takes an admin.
 * The API still carries them, but no form offers them.
 */
export const ADMIN_ONLY_ROLE_PERMISSIONS: readonly RolePermission[] = [
  'create_repo',
  'delete_own_repo',
  'manage_tunnels',
]

export function isSpanning(permission: RolePermission): boolean {
  return SPANNING_ROLE_PERMISSIONS.includes(permission)
}

/** The role permissions a user's effective permissions grant. */
export function heldRolePermissions(role: RoleResponse): RolePermission[] {
  const flags: Record<RolePermission, boolean> = {
    create_agent: role.can_create_agent,
    delete_agent: role.can_delete_agent,
    delete_own_agent: role.can_delete_own_agent,
    create_repo: role.can_create_repo,
    delete_repo: role.can_delete_repo,
    delete_own_repo: role.can_delete_own_repo,
    create_schedule: role.can_create_schedule,
    delete_schedule: role.can_delete_schedule,
    delete_own_schedule: role.can_delete_own_schedule,
    manage_tags: role.can_manage_tags,
    view_all_repos: role.can_view_all_repos,
    manage_tunnels: role.can_manage_tunnels,
    upgrade_agent: role.can_upgrade_agent,
    view_all_agents: role.can_view_all_agents,
  }
  return ROLE_PERMISSIONS.map((p) => p.value).filter((p) => flags[p])
}

/** What the create dialog collects for a restricted token. */
export interface TokenPermissionDraft {
  rolePermissions: RolePermission[]
  repoPermissions: RepoPermission[]
  /** Whether the token is limited to `repoIds`, or reaches every repository its owner does. */
  limitRepos: boolean
  repoIds: number[]
}

export function emptyPermissionDraft(): TokenPermissionDraft {
  return { rolePermissions: [], repoPermissions: [], limitRepos: false, repoIds: [] }
}

/**
 * The permissions to send for a draft. A limited token drops the role
 * permissions no repository list can bound, which the form already hides.
 */
export function draftToPermissions(draft: TokenPermissionDraft): ApiTokenPermissions {
  return {
    role_permissions: draft.limitRepos
      ? draft.rolePermissions.filter((p) => !isSpanning(p))
      : [...draft.rolePermissions],
    repo_permissions: [...draft.repoPermissions],
    repo_ids: draft.limitRepos ? [...draft.repoIds] : null,
  }
}

/**
 * Why a draft cannot be submitted yet, or null when it can: a restricted
 * token needs at least one permission, a limited one at least one
 * repository, and one holding the admin permission every repository
 * permission - the admin endpoints reach repository content without a
 * per-repository check, and the server refuses it too.
 */
export function draftProblem(draft: TokenPermissionDraft): string | null {
  const permissions = draftToPermissions(draft)
  if (permissions.role_permissions.length === 0 && permissions.repo_permissions.length === 0) {
    return 'Pick at least one permission.'
  }
  if (draft.limitRepos && draft.repoIds.length === 0) {
    return 'Pick at least one repository.'
  }
  if (
    permissions.role_permissions.includes('delete_repo') &&
    REPO_PERMISSIONS.some((p) => !permissions.repo_permissions.includes(p.value))
  ) {
    return 'Delete repo (admin) needs every repository permission.'
  }
  return null
}

function labelOf<T extends string>(
  options: readonly { value: T; label: string }[],
  value: T,
): string {
  return options.find((o) => o.value === value)?.label ?? value
}

/**
 * One line saying what a restricted token holds, for the token list:
 * "View, Backup on 2 repositories; Create schedule".
 */
export function permissionSummary(
  permissions: ApiTokenPermissions,
  repoName: (id: number) => string | undefined = () => undefined,
): string {
  const repo = permissions.repo_permissions.map((p) => labelOf(REPO_PERMISSIONS, p))
  const role = permissions.role_permissions.map((p) => labelOf(ROLE_PERMISSIONS, p))
  const ids = permissions.repo_ids
  let where = 'on every repository'
  if (ids !== null) {
    const only = ids.length === 1 ? repoName(ids[0]) : undefined
    where =
      only !== undefined
        ? `on ${only}`
        : `on ${ids.length} ${ids.length === 1 ? 'repository' : 'repositories'}`
  }
  const parts = [
    repo.length > 0 ? `${repo.join(', ')} ${where}` : '',
    role.join(', '),
    repo.length === 0 && ids !== null
      ? `limited to ${ids.length === 1 ? '1 repository' : `${ids.length} repositories`}`
      : '',
  ].filter((part) => part !== '')
  return parts.length > 0 ? parts.join('; ') : 'No permissions'
}
