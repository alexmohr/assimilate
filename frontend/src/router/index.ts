// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import {
  createRouter,
  createWebHistory,
  type RouteLocationNormalized,
  type RouteLocationRaw,
  type RouteRecordRaw,
} from 'vue-router'
import { useAuthStore } from '../stores/auth'
import { useSystemModeStore } from '../stores/systemMode'

/** The `?tab=` the Agents page used for the dependencies it no longer lists. */
function isLegacyDependenciesTab(tab: unknown): tab is 'dependencies' {
  return tab === 'dependencies'
}

export const routes: RouteRecordRaw[] = [
  {
    path: '/login',
    component: () => import('../views/LoginView.vue'),
    name: 'login',
    meta: { public: true },
  },
  {
    path: '/change-password',
    component: () => import('../views/ChangePasswordView.vue'),
    name: 'change-password',
    meta: { changePassword: true },
  },
  { path: '/', component: () => import('../views/DashboardView.vue'), name: 'dashboard' },
  {
    path: '/agents',
    component: () => import('../views/HostsView.vue'),
    name: 'agents',
    // Dependencies were a tab of this page before they got their own; an old
    // link to that tab lands on the page that lists them now.
    beforeEnter: (to) => (isLegacyDependenciesTab(to.query.tab) ? { path: '/dependencies' } : true),
  },
  {
    path: '/dependencies',
    component: () => import('../views/DependenciesView.vue'),
    name: 'dependencies',
  },
  {
    path: '/queue',
    component: () => import('../views/QueueView.vue'),
    name: 'queue',
  },
  {
    path: '/dependencies/new',
    component: () => import('../views/DependencyCreateView.vue'),
    name: 'dependency-create',
    meta: { requiresAdmin: true },
  },
  {
    path: '/agents/:hostname',
    component: () => import('../views/AgentDetailView.vue'),
    name: 'agent-detail',
    props: true,
  },
  { path: '/repos', component: () => import('../views/ReposView.vue'), name: 'repos' },
  {
    path: '/repos/:id',
    component: () => import('../views/RepoDetailView.vue'),
    name: 'repo-detail',
    props: true,
  },
  {
    path: '/repo-hosts/:id',
    component: () => import('../views/RepoHostDetailView.vue'),
    name: 'repo-host-detail',
    props: true,
    meta: { requiresAdmin: true },
  },
  {
    // Read-only for everyone signed in; the edit controls on it are admin only.
    path: '/dependency-hosts/:id',
    component: () => import('../views/DependencyHostDetailView.vue'),
    name: 'dependency-host-detail',
    props: true,
  },
  { path: '/excludes', component: () => import('../views/ExcludesView.vue'), name: 'excludes' },
  { path: '/schedules', component: () => import('../views/SchedulesView.vue'), name: 'schedules' },
  {
    path: '/schedules/new',
    component: () => import('../views/ScheduleCreateView.vue'),
    name: 'schedule-create',
  },
  {
    path: '/schedules/:id',
    component: () => import('../views/ScheduleDetailView.vue'),
    name: 'schedule-detail',
    props: true,
  },
  { path: '/activity', component: () => import('../views/ActivityLogView.vue'), name: 'activity' },
  {
    path: '/users',
    component: () => import('../views/UsersView.vue'),
    name: 'users',
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/users/:id',
    component: () => import('../views/UserDetailView.vue'),
    name: 'user-detail',
    props: true,
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/locations',
    component: () => import('../views/LocationsView.vue'),
    name: 'locations',
    meta: { requiresAdmin: true },
  },
  {
    path: '/system',
    component: () => import('../views/SystemView.vue'),
    name: 'system',
    meta: { requiresAdmin: true },
  },
  {
    path: '/database-storage',
    component: () => import('../views/DatabaseStorageView.vue'),
    name: 'database-storage',
    meta: { requiresAdmin: true },
  },
  {
    path: '/server-backup',
    component: () => import('../views/ServerBackupView.vue'),
    name: 'server-backup',
    meta: { requiresAdmin: true, serverOnly: true },
  },
  // A server quota is set on its repository host's page now; the hosts are
  // reached from the repository list.
  { path: '/server-quotas', redirect: '/repos' },
  {
    path: '/admin/groups',
    component: () => import('../views/GroupsView.vue'),
    name: 'admin-groups',
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/admin/roles',
    component: () => import('../views/RolesView.vue'),
    name: 'admin-roles',
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/tunnels',
    name: 'tunnels',
    component: () => import('../views/TunnelsView.vue'),
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/tunnels/:id',
    name: 'tunnel-detail',
    component: () => import('../views/TunnelDetailView.vue'),
    props: true,
    meta: { requiresAdmin: true, serverOnly: true },
  },
  {
    path: '/notifications',
    name: 'notifications',
    component: () => import('../views/NotificationsView.vue'),
    meta: { requiresAdmin: true },
  },
  {
    path: '/notifications/new',
    component: () => import('../views/NotificationChannelCreateView.vue'),
    name: 'notification-channel-create',
    meta: { requiresAdmin: true },
  },
  {
    path: '/notifications/channels/:id',
    name: 'notification-channel-detail',
    component: () => import('../views/ChannelDetailView.vue'),
    props: true,
    meta: { requiresAdmin: true },
  },
  {
    path: '/audit-log',
    component: () => import('../views/AuditLogView.vue'),
    name: 'audit-log',
    meta: { requiresAdmin: true },
  },
  { path: '/archives', component: () => import('../views/ArchivesView.vue'), name: 'archives' },
  { path: '/tokens', component: () => import('../views/TokensView.vue'), name: 'tokens' },
  { path: '/profile', component: () => import('../views/ProfileView.vue'), name: 'profile' },
  {
    path: '/error',
    component: () => import('../views/ErrorView.vue'),
    name: 'error',
    meta: { public: true },
  },
  {
    path: '/:pathMatch(.*)*',
    component: () => import('../views/NotFoundView.vue'),
    name: 'not-found',
    meta: { public: true },
  },
]

export const router = createRouter({
  history: createWebHistory(),
  routes,
})

/**
 * Decides whether a navigation may proceed, and where to send it instead.
 * Exported so tests can check the order of its checks directly.
 */
export async function navigationGuard(
  to: Pick<RouteLocationNormalized, 'meta' | 'fullPath'>,
): Promise<true | RouteLocationRaw> {
  if (to.meta.public) {
    return true
  }

  const authStore = useAuthStore()
  if (!authStore.user) {
    await authStore.fetchMe()
  }

  if (!authStore.user) {
    return { name: 'login', query: { next: to.fullPath } }
  }

  if (authStore.user.must_change_password && !to.meta.changePassword) {
    return { name: 'change-password' }
  }

  if (to.meta.requiresAdmin && !authStore.isAdmin) {
    return { name: 'dashboard' }
  }

  // Every signed-in page renders the sidebar, which hides server-only pages
  // by mode, so the mode is known before the first render instead of the
  // hidden entries flashing in while it loads. The store caches the answer,
  // so only the first navigation waits on it.
  const systemMode = useSystemModeStore()
  await systemMode.load()

  // The desktop app has one implicit user and one local agent, so user
  // management, RBAC and SSH tunnels have nothing to manage there.
  if (systemMode.hidesRoute(to.meta)) {
    return { name: 'dashboard' }
  }

  return true
}

router.beforeEach(navigationGuard)
