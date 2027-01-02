// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type { HostProvider } from '../types/generated'

/** Where the server serves the documentation built from `docs/`. */
export const DOCS_ROOT = '/docs/'

interface DocsTarget {
  /** The page's file name under `docs/`, without `.md`. */
  page: string
  /** The heading the link lands on: the page's own title, or a section of it. */
  heading: string
  /** The section's anchor; left out for the top of the page. */
  anchor?: string
}

/**
 * Every place in the documentation the app links to. `docs.test.ts` checks
 * each one against the Markdown source, so renaming a heading fails there
 * instead of leaving a link that lands at the top of the wrong page.
 */
export const DOCS_TARGETS = {
  activity: { page: 'activity', heading: 'Activity Log' },
  agentAdd: { page: 'agents', heading: 'Adding an Agent', anchor: 'adding-an-agent' },
  agentChannel: {
    page: 'security',
    heading: 'Agent Channel Encryption',
    anchor: 'agent-channel-encryption',
  },
  agentDeploy: {
    page: 'agents',
    heading: 'SSH Deploy from Dashboard',
    anchor: 'ssh-deploy-from-dashboard',
  },
  agentDetail: { page: 'agents', heading: 'Agent Detail View', anchor: 'agent-detail-view' },
  agentMerge: {
    page: 'agents',
    heading: 'Merging Imported Agents',
    anchor: 'merging-imported-agents',
  },
  agentUpgrade: {
    page: 'agents',
    heading: 'Upgrading Every Agent at Once',
    anchor: 'upgrading-every-agent-at-once',
  },
  agents: { page: 'agents', heading: 'Agent Management' },
  apiTokens: { page: 'profile', heading: 'API Tokens', anchor: 'api-tokens' },
  archives: { page: 'archives', heading: 'Archive Browsing & Extraction' },
  agentSettings: { page: 'agents', heading: 'Settings', anchor: 'settings' },
  auditLog: { page: 'audit-log', heading: 'Audit Log' },
  configExport: {
    page: 'configuration',
    heading: 'Config Export / Import',
    anchor: 'config-export-import',
  },
  databaseRestore: {
    page: 'database-dumps',
    heading: 'Restore a database',
    anchor: 'restore-a-database',
  },
  databaseStorage: {
    page: 'configuration',
    heading: 'Database Storage',
    anchor: 'database-storage',
  },
  dependencies: { page: 'dependency-hosts', heading: 'Dependency Hosts' },
  dependencyCreate: {
    page: 'dependency-hosts',
    heading: 'Adding a Dependency',
    anchor: 'adding-a-dependency',
  },
  dependencyDetail: {
    page: 'dependency-hosts',
    heading: 'The Dependency Page',
    anchor: 'the-dependency-page',
  },
  deployment: {
    page: 'configuration',
    heading: 'Deployment section',
    anchor: 'deployment-section',
  },
  excludes: { page: 'excludes', heading: 'Global Excludes' },
  groups: { page: 'access-control', heading: 'Groups', anchor: 'groups' },
  hostKeyChanged: {
    page: 'ssh-host-keys',
    heading: 'When a host key changes',
    anchor: 'when-a-host-key-changes',
  },
  hostKeyConfirm: {
    page: 'ssh-host-keys',
    heading: 'Confirming a host key',
    anchor: 'confirming-a-host-key',
  },
  metrics: { page: 'metrics', heading: 'Prometheus Metrics' },
  mounts: { page: 'mounts', heading: 'Mounting Archives' },
  notificationChannelCreate: {
    page: 'notifications',
    heading: 'Adding a channel',
    anchor: 'adding-a-channel',
  },
  notificationChannelDetail: {
    page: 'notifications',
    heading: 'The channel page',
    anchor: 'the-channel-page',
  },
  notifications: { page: 'notifications', heading: 'Notifications' },
  profile: { page: 'profile', heading: 'Profile & Preferences' },
  providerBorgbase: { page: 'provider-guides', heading: 'BorgBase', anchor: 'borgbase' },
  providerHetzner: {
    page: 'provider-guides',
    heading: 'Hetzner Storage Box',
    anchor: 'hetzner-storage-box',
  },
  providerRsyncNet: { page: 'provider-guides', heading: 'rsync.net', anchor: 'rsyncnet' },
  providerSelfHosted: {
    page: 'provider-guides',
    heading: 'Self-hosted repository host',
    anchor: 'self-hosted-repository-host',
  },
  queue: { page: 'job-queue', heading: 'Job Queue' },
  recoveryKit: {
    page: 'server-backup',
    heading: 'Export the recovery kit',
    anchor: 'export-the-recovery-kit',
  },
  repositories: { page: 'repositories', heading: 'Repository Management' },
  repositoryCreate: {
    page: 'repositories',
    heading: 'Init New Repository',
    anchor: 'init-new-repository',
  },
  repositoryHost: { page: 'repository-hosts', heading: 'Repository Hosts' },
  repositoryImport: {
    page: 'repositories',
    heading: 'Import Existing Repository',
    anchor: 'import-existing-repository',
  },
  repositoryPassphrase: {
    page: 'repositories',
    heading: 'Setting the passphrase',
    anchor: 'setting-the-passphrase',
  },
  repositoryPermissions: {
    page: 'access-control',
    heading: 'Per-Repository Permissions',
    anchor: 'per-repository-permissions',
  },
  repositoryRelocation: {
    page: 'repositories',
    heading: 'Repository Relocation Safety',
    anchor: 'repository-relocation-safety',
  },
  restoreTarget: { page: 'archives', heading: 'Where to restore', anchor: 'where-to-restore' },
  roles: { page: 'access-control', heading: 'Roles', anchor: 'roles' },
  scheduleCreate: {
    page: 'scheduling',
    heading: 'Creating a Schedule',
    anchor: 'creating-a-schedule',
  },
  scheduleDetail: {
    page: 'scheduling',
    heading: 'Schedule Detail Tabs',
    anchor: 'schedule-detail-tabs',
  },
  schedules: { page: 'scheduling', heading: 'Scheduling & Retention' },
  serverBackup: { page: 'server-backup', heading: 'Server Backup' },
  sshKeys: {
    page: 'repositories',
    heading: 'SSH Setup Prerequisites',
    anchor: 'ssh-setup-prerequisites',
  },
  sso: { page: 'sso', heading: 'Single Sign-On' },
  systemSettings: {
    page: 'configuration',
    heading: 'System Settings',
    anchor: 'system-settings',
  },
  tunnelCreate: { page: 'ssh-tunnels', heading: 'Creating a Tunnel', anchor: 'creating-a-tunnel' },
  tunnelDetail: { page: 'ssh-tunnels', heading: 'Tunnel Page', anchor: 'tunnel-page' },
  tunnels: { page: 'ssh-tunnels', heading: 'SSH Tunnel Management' },
  undoDeletes: { page: 'append-only', heading: 'Undoing deletes', anchor: 'undoing-deletes' },
  deleteArchive: {
    page: 'append-only',
    heading: 'Deleting archives',
    anchor: 'deleting-archives',
  },
  users: { page: 'access-control', heading: 'Access Control' },
  vmRestore: { page: 'vm-snapshots', heading: 'Restore a domain', anchor: 'restore-a-domain' },
  agentAliases: {
    page: 'agents',
    heading: 'Hostname Aliases (Glob Patterns)',
    anchor: 'hostname-aliases-glob-patterns',
  },
  agentPower: {
    page: 'power-management',
    heading: "Configuring an Agent's Host",
    anchor: 'configuring-an-agents-host',
  },
  appearance: { page: 'profile', heading: 'Appearance', anchor: 'appearance' },
  appendOnly: { page: 'append-only', heading: 'Append-only Repositories' },
  borgConsole: { page: 'repositories', heading: 'Borg Console', anchor: 'borg-console' },
  changePassword: { page: 'profile', heading: 'Change Password', anchor: 'change-password' },
  channelContent: { page: 'notifications', heading: 'Custom Content', anchor: 'custom-content' },
  channelEvents: { page: 'notifications', heading: 'Supported Events', anchor: 'supported-events' },
  channelHistory: {
    page: 'notifications',
    heading: 'Delivery History',
    anchor: 'delivery-history',
  },
  channelLink: {
    page: 'notifications',
    heading: 'Where a channel links to',
    anchor: 'where-a-channel-links-to',
  },
  channelReport: { page: 'notifications', heading: 'Summary Report', anchor: 'summary-report' },
  channelScope: { page: 'notifications', heading: 'Channel Scope', anchor: 'channel-scope' },
  channelTypes: { page: 'notifications', heading: 'Channels', anchor: 'channels' },
  dashboardAttention: { page: 'dashboard', heading: 'Needs Attention', anchor: 'needs-attention' },
  dashboardCapacity: {
    page: 'dashboard',
    heading: 'Repository Capacity',
    anchor: 'repository-capacity',
  },
  dashboardCoverage: {
    page: 'dashboard',
    heading: 'Protection Coverage',
    anchor: 'protection-coverage',
  },
  dashboardStats: { page: 'dashboard', heading: 'Backup Stats', anchor: 'backup-stats' },
  databaseHost: { page: 'database-dumps', heading: 'Configure a host', anchor: 'configure-a-host' },
  dependencyPower: {
    page: 'dependency-hosts',
    heading: 'Power & Dependencies',
    anchor: 'power-dependencies',
  },
  dependencyUsedBy: { page: 'dependency-hosts', heading: 'Used By', anchor: 'used-by' },
  filesystemSources: { page: 'scheduling', heading: 'Files', anchor: 'files' },
  hostPolicy: { page: 'host-policy', heading: 'Host Policy' },
  hostQuota: { page: 'server-quotas', heading: 'Host Storage Quotas' },
  locations: { page: 'locations', heading: 'Locations' },
  offsiteCopy: { page: 'offsite-copies', heading: 'Offsite Copies' },
  power: { page: 'power-management', heading: 'Power Management' },
  powerSchedule: {
    page: 'power-management',
    heading: 'Per-Schedule Overrides',
    anchor: 'per-schedule-overrides',
  },
  profileSso: { page: 'profile', heading: 'Single Sign-On', anchor: 'single-sign-on' },
  protectionScore: { page: 'protection-score', heading: 'Protection Score' },
  quota: { page: 'quotas', heading: 'Storage Quotas' },
  repositoryCopy: {
    page: 'offsite-copies',
    heading: 'Copies in another repository',
    anchor: 'copies-in-another-repository',
  },
  repositoryEdit: {
    page: 'repositories',
    heading: 'Editing and Deleting',
    anchor: 'editing-and-deleting',
  },
  repositoryHostConnection: {
    page: 'repository-hosts',
    heading: 'Connection',
    anchor: 'connection',
  },
  repositoryHostPower: {
    page: 'power-management',
    heading: 'Configuring a Repository Host',
    anchor: 'configuring-a-repository-host',
  },
  repositoryTags: { page: 'repositories', heading: 'Repository Tags', anchor: 'repository-tags' },
  scheduleCommands: {
    page: 'scheduling',
    heading: 'Pre- and Post-Backup Commands',
    anchor: 'pre-and-post-backup-commands',
  },
  scheduleCron: {
    page: 'scheduling',
    heading: 'Cron Expression Builder',
    anchor: 'cron-expression-builder',
  },
  schedulePreview: {
    page: 'scheduling',
    heading: 'What each host will back up',
    anchor: 'what-each-host-will-back-up',
  },
  scheduleRetention: {
    page: 'scheduling',
    heading: 'Retention Policy',
    anchor: 'retention-policy',
  },
  scheduleTargets: { page: 'scheduling', heading: 'Backup targets', anchor: 'backup-targets' },
  scheduleVmsAndDatabases: {
    page: 'scheduling',
    heading: 'Virtual machines and databases',
    anchor: 'virtual-machines-and-databases',
  },
  sessions: { page: 'profile', heading: 'Sessions', anchor: 'sessions' },
  totp: {
    page: 'profile',
    heading: 'Two-Factor Authentication (TOTP)',
    anchor: 'two-factor-authentication-totp',
  },
  vmHost: { page: 'vm-snapshots', heading: 'Configure a host', anchor: 'configure-a-host' },
} as const satisfies Record<string, DocsTarget>

export type DocsTopic = keyof typeof DOCS_TARGETS

/** The setup guide for each repository host provider. */
export const PROVIDER_DOCS: Record<HostProvider, DocsTopic> = {
  generic: 'providerSelfHosted',
  hetzner: 'providerHetzner',
  rsync_net: 'providerRsyncNet',
  borgbase: 'providerBorgbase',
}

export function docsUrl(topic: DocsTopic): string {
  const target: DocsTarget = DOCS_TARGETS[topic]
  const page = `${DOCS_ROOT}${target.page}/`
  return target.anchor === undefined ? page : `${page}#${target.anchor}`
}
