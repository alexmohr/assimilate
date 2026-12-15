// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import type { RoleResponse } from '../types/generated'
import {
  REPO_PERMISSIONS,
  ROLE_PERMISSIONS,
  draftProblem,
  draftToPermissions,
  emptyPermissionDraft,
  heldRolePermissions,
  isSpanning,
  permissionSummary,
} from './tokenPermissions'

function role(overrides: Partial<RoleResponse> = {}): RoleResponse {
  return {
    id: 0,
    name: 'effective',
    created_at: '2026-01-01T00:00:00Z',
    can_create_agent: false,
    can_delete_agent: false,
    can_delete_own_agent: false,
    can_create_repo: false,
    can_delete_repo: false,
    can_delete_own_repo: false,
    can_create_schedule: false,
    can_delete_schedule: false,
    can_delete_own_schedule: false,
    can_manage_tags: false,
    can_view_all_repos: false,
    can_manage_tunnels: false,
    can_upgrade_agent: false,
    can_view_all_agents: false,
    ...overrides,
  }
}

describe('permission lists', () => {
  it('lists every role and repository permission once', () => {
    expect(new Set(ROLE_PERMISSIONS.map((p) => p.value)).size).toBe(14)
    expect(REPO_PERMISSIONS.map((p) => p.value)).toEqual([
      'view',
      'backup',
      'modify_schedules',
      'extract',
      'delete',
    ])
  })

  it('marks the permissions that reach past a repository list as spanning', () => {
    expect(isSpanning('delete_repo')).toBe(true)
    expect(isSpanning('view_all_repos')).toBe(true)
    expect(isSpanning('view_all_agents')).toBe(true)
    expect(isSpanning('upgrade_agent')).toBe(true)
    expect(isSpanning('create_schedule')).toBe(false)
  })
})

describe('heldRolePermissions', () => {
  it('lists only what the role grants, in the roles page order', () => {
    expect(heldRolePermissions(role({ can_manage_tags: true, can_create_agent: true }))).toEqual([
      'create_agent',
      'manage_tags',
    ])
    expect(heldRolePermissions(role())).toEqual([])
  })
})

describe('draftToPermissions', () => {
  it('reaches every repository unless limited', () => {
    expect(
      draftToPermissions({
        ...emptyPermissionDraft(),
        repoPermissions: ['view'],
        repoIds: [3],
      }),
    ).toEqual({ role_permissions: [], repo_permissions: ['view'], repo_ids: null })
  })

  it('drops the spanning role permissions from a limited token', () => {
    expect(
      draftToPermissions({
        rolePermissions: ['delete_repo', 'manage_tags', 'view_all_agents'],
        repoPermissions: ['backup'],
        limitRepos: true,
        repoIds: [3, 5],
      }),
    ).toEqual({
      role_permissions: ['manage_tags'],
      repo_permissions: ['backup'],
      repo_ids: [3, 5],
    })
  })
})

describe('draftProblem', () => {
  it('needs a permission', () => {
    expect(draftProblem(emptyPermissionDraft())).toBe('Pick at least one permission.')
    expect(
      draftProblem({
        ...emptyPermissionDraft(),
        rolePermissions: ['delete_repo'],
        limitRepos: true,
        repoIds: [1],
      }),
    ).toBe('Pick at least one permission.')
  })

  it('needs every repository permission with the admin permission', () => {
    const admin = { ...emptyPermissionDraft(), rolePermissions: ['delete_repo' as const] }
    expect(draftProblem({ ...admin, repoPermissions: ['view', 'backup'] })).toBe(
      'Delete repo (admin) needs every repository permission.',
    )
    expect(
      draftProblem({
        ...admin,
        repoPermissions: ['view', 'backup', 'modify_schedules', 'extract', 'delete'],
      }),
    ).toBeNull()
  })

  it('needs a repository when limited to some', () => {
    const draft = { ...emptyPermissionDraft(), repoPermissions: ['view' as const] }
    expect(draftProblem({ ...draft, limitRepos: true })).toBe('Pick at least one repository.')
    expect(draftProblem({ ...draft, limitRepos: true, repoIds: [2] })).toBeNull()
    expect(draftProblem(draft)).toBeNull()
  })
})

describe('permissionSummary', () => {
  it('says what a token holds and where', () => {
    expect(
      permissionSummary({
        role_permissions: ['create_schedule'],
        repo_permissions: ['view', 'backup'],
        repo_ids: null,
      }),
    ).toBe('View, Backup on every repository; Create schedule')
    expect(
      permissionSummary({ role_permissions: [], repo_permissions: ['extract'], repo_ids: [1, 2] }),
    ).toBe('Extract on 2 repositories')
  })

  it('names a single repository when it can', () => {
    const names: Record<number, string> = { 4: 'web-daily' }
    expect(
      permissionSummary(
        { role_permissions: [], repo_permissions: ['view'], repo_ids: [4] },
        (id) => names[id],
      ),
    ).toBe('View on web-daily')
    expect(
      permissionSummary({ role_permissions: [], repo_permissions: ['view'], repo_ids: [4] }),
    ).toBe('View on 1 repository')
  })

  it('says where a token with only role permissions is limited to', () => {
    expect(
      permissionSummary({ role_permissions: ['manage_tags'], repo_permissions: [], repo_ids: [7] }),
    ).toBe('Manage tags; limited to 1 repository')
    expect(permissionSummary({ role_permissions: [], repo_permissions: [], repo_ids: null })).toBe(
      'No permissions',
    )
  })
})
