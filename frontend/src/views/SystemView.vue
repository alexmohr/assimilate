<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, reactive, onMounted } from 'vue'
import {
  exportConfig as apiExportConfig,
  getSshPublicKey,
  getSystemSettings,
  getSystemVersion,
  importConfig as apiImportConfig,
  regenerateAdminSshKey,
  regenerateSshKey,
  resetSystem as apiResetSystem,
  updateSystemSettings,
} from '../api/system'
import { useClipboard } from '../composables/useClipboard'
import { useTimezone } from '../composables/useTimezone'
import { useTimeout } from '../composables/useTimeout'
import { extractError } from '../utils/error'
import { badgeClass } from '../utils/badge'
import AgentChannelKey from '../components/AgentChannelKey.vue'
import BaseSpinner from '../components/BaseSpinner.vue'
import BorgbaseAccountPanel from '../components/BorgbaseAccountPanel.vue'
import MetricsSettingsPanel from '../components/MetricsSettingsPanel.vue'
import SettingsRail, { type SettingsSections } from '../components/SettingsRail.vue'
import SshHostKeyScanPanel from '../components/SshHostKeyScanPanel.vue'
import SshKeyRotationNotice from '../components/SshKeyRotationNotice.vue'
import TimezoneSelect from '../components/TimezoneSelect.vue'
import type {
  ImportResultResponse,
  SettingsResponse,
  SshKeyRegeneratedResponse,
  SystemResetResponse,
  VersionResponse,
} from '../types/generated'
import BaseModal from '../components/BaseModal.vue'

const publicKey = ref('')
/** The key the server logs in to agent hosts with; never offered to agents. */
const adminPublicKey = ref('')
const loading = ref(true)
const error = ref('')
const { copied, copy: copyToClipboard } = useClipboard()
const { copied: adminCopied, copy: copyAdminKey } = useClipboard()
const { setTimezone } = useTimezone()
const regenerating = ref(false)
const showRegenConfirm = ref(false)
const regenError = ref('')
/** What the last regeneration left to do, shown under the new key. */
const regenResult = ref<SshKeyRegeneratedResponse | null>(null)
const regeneratingAdmin = ref(false)
const showAdminRegenConfirm = ref(false)
const adminRegenError = ref('')

const settingsLoading = ref(true)
const settingsError = ref('')
const settingsSaving = ref(false)
const settingsSaved = ref(false)
const settingsSavedTimeout = useTimeout()
const settingsForm = reactive({
  timezone: '',
  retention_days: 7,
  report_retention_days: 0,
  failed_report_retention_days: 365,
  system_event_retention_days: 90,
  notification_delivery_retention_days: 30,
  run_event_retention_days: 90,
  archive_index_retention_days: 0,
  borg_query_timeout_secs: 300,
  backup_stall_timeout_secs: 3600,
  started_run_limit_hours: 48,
  session_idle_timeout_minutes: 480,
  public_url: '',
})

type RetentionKey =
  | 'report_retention_days'
  | 'failed_report_retention_days'
  | 'system_event_retention_days'
  | 'notification_delivery_retention_days'
  | 'run_event_retention_days'
  | 'archive_index_retention_days'

/**
 * The server's limit on every retention row, `RetentionDays::MAX_DAYS` in
 * `crates/server/src/settings.rs`: a hundred years.
 */
const RETENTION_MAX_DAYS = 36500

/**
 * The rows of the Keep for table, each a retention setting in days. The old
 * catch-all `retention_days` is not among them: the server falls back to it
 * only for a setting that was never saved, and saving this form saves every
 * one of them, so it would be a box that changes nothing. The form still
 * sends the value it loaded, which the server requires.
 */
const RETENTION_ROWS: readonly {
  key: RetentionKey
  label: string
  hint: string
}[] = [
  {
    key: 'report_retention_days',
    label: 'Reports',
    hint: 'Successful and archived reports.',
  },
  {
    key: 'failed_report_retention_days',
    label: 'Failed reports',
    hint: 'Failed reports, and reports without an archive.',
  },
  {
    key: 'system_event_retention_days',
    label: 'System events',
    hint: 'System events.',
  },
  {
    key: 'notification_delivery_retention_days',
    label: 'Notification deliveries',
    hint: 'The history of notification delivery attempts.',
  },
  {
    key: 'run_event_retention_days',
    label: 'Run timelines',
    hint: "A run's power-management event timeline.",
  },
  {
    key: 'archive_index_retention_days',
    label: 'Archive browse indexes',
    hint: "An archive's browse index, counted from when it was last browsed or indexed. The next browse rebuilds it.",
  },
]

/** Deployment-time configuration the server reports but the form cannot change. */
const secureCookies = ref<boolean | null>(null)

const versionInfo = ref<VersionResponse | null>(null)
const versionLoading = ref(true)
const versionError = ref('')

onMounted(async () => {
  try {
    const res = await getSshPublicKey()
    publicKey.value = res.public_key
    adminPublicKey.value = res.admin_public_key
  } catch (e: unknown) {
    error.value = extractError(e, 'Failed to load SSH public key')
  } finally {
    loading.value = false
  }

  try {
    const res = await getSystemSettings()
    fillSettingsForm(res)
    settingsForm.timezone = res.timezone || Intl.DateTimeFormat().resolvedOptions().timeZone
  } catch (e: unknown) {
    settingsError.value = extractError(e, 'Failed to load settings')
  } finally {
    settingsLoading.value = false
  }

  try {
    versionInfo.value = await getSystemVersion()
  } catch (e: unknown) {
    versionError.value = extractError(e, 'Failed to load version info')
  } finally {
    versionLoading.value = false
  }
})

async function regenerateKey(): Promise<void> {
  regenerating.value = true
  regenError.value = ''
  try {
    const res = await regenerateSshKey()
    publicKey.value = res.public_key
    regenResult.value = res
    showRegenConfirm.value = false
  } catch (e: unknown) {
    regenError.value = extractError(e, 'Failed to regenerate key')
  } finally {
    regenerating.value = false
  }
}

async function regenerateAdminKey(): Promise<void> {
  regeneratingAdmin.value = true
  adminRegenError.value = ''
  try {
    const res = await regenerateAdminSshKey()
    adminPublicKey.value = res.admin_public_key
    showAdminRegenConfirm.value = false
  } catch (e: unknown) {
    adminRegenError.value = extractError(e, 'Failed to regenerate key')
  } finally {
    regeneratingAdmin.value = false
  }
}

const exporting = ref(false)
const exportError = ref('')

const importing = ref(false)
const importError = ref('')
const importResult = ref<ImportResultResponse | null>(null)
const importFileInput = ref<HTMLInputElement | null>(null)
const importFileName = ref('')

async function exportConfig(): Promise<void> {
  exporting.value = true
  exportError.value = ''
  try {
    const data = await apiExportConfig()
    const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    const date = new Date().toISOString().slice(0, 10)
    a.download = `assimilate-config-${date}.json`
    a.click()
    URL.revokeObjectURL(url)
  } catch (e: unknown) {
    exportError.value = extractError(e, 'Export failed')
  } finally {
    exporting.value = false
  }
}

function onImportFileChange(event: Event): void {
  const target = event.target as HTMLInputElement
  importFileName.value = target.files?.[0]?.name ?? ''
  importResult.value = null
  importError.value = ''
}

async function importConfig(): Promise<void> {
  const file = importFileInput.value?.files?.[0]
  if (!file) {
    importError.value = 'Please select a file'
    return
  }
  importing.value = true
  importError.value = ''
  importResult.value = null
  try {
    const text = await file.text()
    const payload: unknown = JSON.parse(text)
    importResult.value = await apiImportConfig(payload)
    if (importFileInput.value) {
      importFileInput.value.value = ''
    }
    importFileName.value = ''
  } catch (e: unknown) {
    importError.value = extractError(e, 'Import failed')
  } finally {
    importing.value = false
  }
}

/** Copies what the server holds into the form, after a load and after a save alike. */
function fillSettingsForm(res: SettingsResponse): void {
  settingsForm.timezone = res.timezone
  settingsForm.retention_days = Number(res.retention_days)
  settingsForm.report_retention_days = Number(res.report_retention_days)
  settingsForm.failed_report_retention_days = Number(res.failed_report_retention_days)
  settingsForm.system_event_retention_days = Number(res.system_event_retention_days)
  settingsForm.notification_delivery_retention_days = Number(
    res.notification_delivery_retention_days,
  )
  settingsForm.run_event_retention_days = Number(res.run_event_retention_days)
  settingsForm.archive_index_retention_days = Number(res.archive_index_retention_days)
  settingsForm.borg_query_timeout_secs = Number(res.borg_query_timeout_secs)
  settingsForm.backup_stall_timeout_secs = Number(res.backup_stall_timeout_secs)
  settingsForm.started_run_limit_hours = Number(res.started_run_limit_hours)
  settingsForm.session_idle_timeout_minutes = res.session_idle_timeout_minutes ?? 480
  settingsForm.public_url = res.public_url ?? ''
  secureCookies.value = res.secure_cookies
}

async function saveSettings(): Promise<void> {
  settingsSaving.value = true
  settingsSaved.value = false
  settingsError.value = ''
  try {
    const res = await updateSystemSettings({
      retention_days: settingsForm.retention_days,
      report_retention_days: settingsForm.report_retention_days,
      failed_report_retention_days: settingsForm.failed_report_retention_days,
      system_event_retention_days: settingsForm.system_event_retention_days,
      notification_delivery_retention_days: settingsForm.notification_delivery_retention_days,
      run_event_retention_days: settingsForm.run_event_retention_days,
      archive_index_retention_days: settingsForm.archive_index_retention_days,
      timezone: settingsForm.timezone || undefined,
      borg_query_timeout_secs: settingsForm.borg_query_timeout_secs,
      backup_stall_timeout_secs: settingsForm.backup_stall_timeout_secs,
      started_run_limit_hours: settingsForm.started_run_limit_hours,
      session_idle_timeout_minutes: settingsForm.session_idle_timeout_minutes,
      public_url: settingsForm.public_url.trim(),
    })
    fillSettingsForm(res)
    setTimezone(res.timezone || undefined)
    settingsSaved.value = true
    settingsSavedTimeout.start(() => {
      settingsSaved.value = false
    }, 2000)
  } catch (e: unknown) {
    settingsError.value = extractError(e, 'Failed to save settings')
  } finally {
    settingsSaving.value = false
  }
}

const showResetConfirm = ref(false)
const resetting = ref(false)
const resetError = ref('')
const resetResult = ref<SystemResetResponse | null>(null)

async function resetSystem(): Promise<void> {
  resetting.value = true
  resetError.value = ''
  resetResult.value = null
  try {
    resetResult.value = await apiResetSystem()
    showResetConfirm.value = false
  } catch (e: unknown) {
    resetError.value = extractError(e, 'Reset failed')
  } finally {
    resetting.value = false
  }
}

type SystemSection =
  | 'version'
  | 'ssh'
  | 'channel'
  | 'settings'
  | 'deployment'
  | 'metrics'
  | 'borgbase'
  | 'config'
  | 'danger'

/** Deployment is listed only once the server has said how it was started. */
const sections = computed<SettingsSections<SystemSection>>(() => [
  { id: 'version', label: 'Version' },
  { id: 'ssh', label: 'SSH public key' },
  { id: 'channel', label: 'Agent channel key' },
  { id: 'settings', label: 'Settings' },
  ...(secureCookies.value !== null ? [{ id: 'deployment', label: 'Deployment' } as const] : []),
  { id: 'metrics', label: 'Prometheus metrics' },
  { id: 'borgbase', label: 'BorgBase' },
  { id: 'config', label: 'Configuration export / import' },
  { id: 'danger', label: 'Danger zone', danger: true },
])
const section = ref<SystemSection>('version')
</script>

<template>
  <div class="page">
    <div class="page-header">
      <h1 class="page-title">System</h1>
    </div>

    <SettingsRail
      v-slot="{ section: current }"
      :sections="sections"
      :section="section"
      label="System settings sections"
      @update:section="section = $event"
    >
      <template v-if="current === 'version'">
        <BaseSpinner
          v-if="versionLoading"
          size="lg"
        />
        <div
          v-else-if="versionError"
          class="state-msg state-msg--inline state-error"
        >
          {{ versionError }}
        </div>
        <dl
          v-else-if="versionInfo"
          class="info-grid"
        >
          <dt>Server</dt>
          <dd class="mono">{{ versionInfo.server_version }}</dd>
          <dt>Built</dt>
          <dd class="mono">{{ versionInfo.build_timestamp }}</dd>
          <template v-if="versionInfo.agent_version">
            <dt>Agent</dt>
            <dd class="mono">{{ versionInfo.agent_version }}</dd>
          </template>
        </dl>
      </template>

      <template v-else-if="current === 'ssh'">
        <BaseSpinner
          v-if="loading"
          size="lg"
        />
        <div
          v-else-if="error"
          class="state-msg state-msg--inline state-error"
        >
          {{ error }}
        </div>
        <div
          v-else
          class="ssh-keys"
        >
          <section
            class="ssh-key"
            aria-labelledby="ssh-key-repository"
            data-testid="ssh-key-repository"
          >
            <div class="pane-head">
              <h3
                id="ssh-key-repository"
                class="section-title"
              >
                Repository key
              </h3>
              <button
                class="btn btn-sm btn-ghost btn-danger-text"
                @click="showRegenConfirm = true"
              >
                Regenerate
              </button>
            </div>
            <p class="pane-lede">
              Add this key to <code>~/.ssh/authorized_keys</code> on your borg repository hosts.
              Agents borrow it through SSH agent forwarding, so restrict it there with
              <code>command="borg serve ...",restrict</code>.
            </p>
            <div class="token-box token-box--block">
              <pre class="token-text token-text--plain">{{ publicKey }}</pre>
              <button
                class="btn btn-sm btn-ghost"
                @click="copyToClipboard(publicKey)"
              >
                {{ copied ? 'Copied!' : 'Copy' }}
              </button>
            </div>
            <SshKeyRotationNotice
              v-if="regenResult"
              :result="regenResult"
            />
          </section>

          <section
            class="ssh-key"
            aria-labelledby="ssh-key-admin"
            data-testid="ssh-key-admin"
          >
            <div class="pane-head">
              <h3
                id="ssh-key-admin"
                class="section-title"
              >
                Admin key
              </h3>
              <button
                class="btn btn-sm btn-ghost btn-danger-text"
                @click="showAdminRegenConfirm = true"
              >
                Regenerate
              </button>
            </div>
            <p class="pane-lede">
              The server logs in to agent hosts with this key to deploy, start, stop and shut down
              the agent, and for SSH tunnels. <strong>Deploy SSH key</strong> on an agent's page
              installs it. Agents never get it, so do not add it to a repository host.
            </p>
            <div class="token-box token-box--block">
              <pre class="token-text token-text--plain">{{ adminPublicKey }}</pre>
              <button
                class="btn btn-sm btn-ghost"
                @click="copyAdminKey(adminPublicKey)"
              >
                {{ adminCopied ? 'Copied!' : 'Copy' }}
              </button>
            </div>
          </section>

          <section
            class="ssh-key"
            aria-labelledby="ssh-host-keys"
            data-testid="ssh-host-keys"
          >
            <div class="pane-head">
              <h3
                id="ssh-host-keys"
                class="section-title"
              >
                Host keys
              </h3>
            </div>
            <p class="pane-lede">
              The server logs in only to hosts whose SSH host key an admin pinned. A request that
              reaches a new host asks you to confirm its key; scan a host here to pin it before
              anything needs it, such as a host the server shuts down after a backup.
            </p>
            <SshHostKeyScanPanel />
          </section>
        </div>
      </template>

      <template v-else-if="current === 'channel'">
        <p class="pane-lede">
          Every agent connection is encrypted end to end, and an agent only talks to a server that
          proves it holds this key. The key is derived from <code>ASSIMILATE_SECRET_KEY</code>, so
          it changes only if that does.
        </p>
        <AgentChannelKey />
      </template>

      <template v-else-if="current === 'settings'">
        <BaseSpinner
          v-if="settingsLoading"
          size="lg"
        />
        <template v-else>
          <div
            v-if="settingsError"
            class="state-msg state-msg--inline state-error"
          >
            {{ settingsError }}
          </div>

          <form
            class="form-stack"
            @submit.prevent="saveSettings"
          >
            <div class="field">
              <label
                class="field-label"
                for="settings-timezone"
              >
                Timezone
              </label>
              <TimezoneSelect
                id="settings-timezone"
                v-model="settingsForm.timezone"
                placeholder="e.g. Europe/Berlin"
              />
              <span class="field-hint"
                >IANA timezone for schedule evaluation and time display. Leave empty to use the
                server's local timezone.</span
              >
            </div>

            <div class="field">
              <label
                class="field-label"
                for="settings-public-url"
              >
                Public URL
              </label>
              <input
                id="settings-public-url"
                v-model="settingsForm.public_url"
                type="url"
                placeholder="https://backups.example.com"
                class="input"
              />
              <span class="field-hint"
                >Address this server is reached at, used for links in email and webhook
                notifications. Scheme and host only - no path. Leave empty to send notifications
                without links.</span
              >
            </div>

            <!-- How long each kind of history is kept: one table, a name and
                 a short box per row, and the note said once under it. -->
            <div class="field">
              <span
                id="settings-retention-label"
                class="field-label"
                >Keep for</span
              >
              <div class="table-wrap">
                <table
                  class="retention-table"
                  aria-labelledby="settings-retention-label"
                >
                  <tbody>
                    <tr
                      v-for="row in RETENTION_ROWS"
                      :key="row.key"
                    >
                      <td>
                        <label
                          :for="`settings-${row.key}`"
                          :title="row.hint"
                          >{{ row.label }}</label
                        >
                      </td>
                      <td class="retention-value">
                        <input
                          :id="`settings-${row.key}`"
                          v-model.number="settingsForm[row.key]"
                          type="number"
                          min="0"
                          :max="RETENTION_MAX_DAYS"
                          step="1"
                          class="input retention-input"
                        />
                        <span class="retention-unit">days</span>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
              <span class="field-hint"
                >0 keeps it forever. At most {{ RETENTION_MAX_DAYS }} days (100 years).</span
              >
            </div>

            <!-- The timeouts, laid out like Keep for above them. -->
            <div class="field">
              <span
                id="settings-timeouts-label"
                class="field-label"
                >Timeouts</span
              >
              <div class="table-wrap">
                <table
                  class="retention-table"
                  aria-labelledby="settings-timeouts-label"
                >
                  <tbody>
                    <tr>
                      <td>
                        <label
                          for="settings-borg-timeout"
                          title="The longest a single borg list or borg info may take, from 1 to 604800 seconds (a week). Applies to the next query, no restart needed."
                          >Borg queries</label
                        >
                      </td>
                      <td class="retention-value">
                        <input
                          id="settings-borg-timeout"
                          v-model.number="settingsForm.borg_query_timeout_secs"
                          type="number"
                          min="1"
                          max="604800"
                          step="1"
                          class="input retention-input"
                        />
                        <span class="retention-unit">seconds</span>
                      </td>
                    </tr>
                    <tr>
                      <td>
                        <label
                          for="settings-stall-timeout"
                          title="An agent stops a borg create that makes no progress for this long, fails the run naming the file it was stuck on, and frees the repository. From 900 to 604800 seconds (a week). Sent to every connected agent when saved."
                          >Stalled backup</label
                        >
                      </td>
                      <td class="retention-value">
                        <input
                          id="settings-stall-timeout"
                          v-model.number="settingsForm.backup_stall_timeout_secs"
                          type="number"
                          min="900"
                          max="604800"
                          step="1"
                          class="input retention-input"
                        />
                        <span class="retention-unit">seconds</span>
                      </td>
                    </tr>
                    <tr>
                      <td>
                        <label
                          for="settings-run-limit"
                          title="The server stops a backup still running after this long and marks it failed, with an alert. From 1 to 720 hours (30 days). Raise it if a first backup of a large host takes longer."
                          >Longest backup</label
                        >
                      </td>
                      <td class="retention-value">
                        <input
                          id="settings-run-limit"
                          v-model.number="settingsForm.started_run_limit_hours"
                          type="number"
                          min="1"
                          max="720"
                          step="1"
                          class="input retention-input"
                        />
                        <span class="retention-unit">hours</span>
                      </td>
                    </tr>
                    <tr>
                      <td>
                        <label
                          for="settings-idle-timeout"
                          title="Minutes of inactivity before a session expires. Does not apply to Remember me sessions."
                          >Idle session</label
                        >
                      </td>
                      <td class="retention-value">
                        <input
                          id="settings-idle-timeout"
                          v-model.number="settingsForm.session_idle_timeout_minutes"
                          type="number"
                          min="1"
                          step="1"
                          class="input retention-input"
                        />
                        <span class="retention-unit">minutes</span>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
              <span class="field-hint"
                >Defaults: 300 seconds, 3600 seconds, 48 hours, 480 minutes. A "Remember me" sign-in
                does not time out.</span
              >
            </div>

            <div class="info-actions">
              <button
                class="btn btn-primary"
                type="submit"
                :disabled="settingsSaving"
              >
                {{ settingsSaving ? 'Saving...' : 'Save' }}
              </button>
              <span
                v-if="settingsSaved"
                class="save-success"
              >
                Settings saved
              </span>
            </div>
          </form>
        </template>
      </template>

      <template v-else-if="current === 'deployment'">
        <p class="pane-lede">
          Set through environment variables when the server starts. To change one, update your
          deployment and restart the server.
        </p>
        <dl class="info-grid">
          <dt>Secure cookies</dt>
          <dd>
            <span
              id="deployment-secure-cookies"
              class="badge"
              :class="badgeClass(secureCookies ? 'success' : 'warning')"
            >
              {{ secureCookies ? 'On' : 'Off' }}
            </span>
            <span class="field-hint">
              <code>ASSIMILATE_SECURE_COOKIES</code>.
              {{
                secureCookies
                  ? 'Session cookies need HTTPS, and responses send Strict-Transport-Security.'
                  : 'Session cookies also work over plain HTTP. Only use this for local development.'
              }}
            </span>
          </dd>
        </dl>
      </template>

      <MetricsSettingsPanel
        v-else-if="current === 'metrics'"
        embedded
      />

      <BorgbaseAccountPanel
        v-else-if="current === 'borgbase'"
        embedded
      />

      <template v-else-if="current === 'config'">
        <p class="pane-lede">
          Export host and schedule configuration as JSON for backup or migration. Importing restores
          hosts and schedules by name; repositories must exist before importing.
        </p>

        <div class="config-io-section">
          <div class="config-io-row">
            <div class="config-io-label">Export</div>
            <div class="config-io-controls">
              <button
                class="btn btn-sm btn-ghost"
                :disabled="exporting"
                @click="exportConfig"
              >
                {{ exporting ? 'Exporting...' : 'Download JSON' }}
              </button>
              <span
                v-if="exportError"
                class="config-io-error"
              >
                {{ exportError }}
              </span>
            </div>
          </div>

          <div class="config-io-row">
            <div class="config-io-label">Import</div>
            <div class="config-io-controls">
              <label class="file-label">
                <input
                  ref="importFileInput"
                  type="file"
                  accept=".json,application/json"
                  class="file-input-hidden"
                  @change="onImportFileChange"
                />
                <span class="btn btn-sm btn-ghost">Choose File</span>
                <span
                  v-if="importFileName"
                  class="file-name"
                >
                  {{ importFileName }}
                </span>
                <span
                  v-else
                  class="file-name muted"
                >
                  No file chosen
                </span>
              </label>
              <button
                class="btn btn-sm btn-primary"
                :disabled="importing || !importFileName"
                @click="importConfig"
              >
                {{ importing ? 'Importing...' : 'Import' }}
              </button>
            </div>
          </div>

          <div
            v-if="importError"
            class="config-io-error"
          >
            {{ importError }}
          </div>

          <div
            v-if="importResult"
            class="import-result"
          >
            <div class="import-stats">
              <span>Hosts created: {{ importResult.hosts_created }}</span>
              <span>Hosts updated: {{ importResult.hosts_updated }}</span>
              <span>Schedules created: {{ importResult.schedules_created }}</span>
              <span>Repos created: {{ importResult.repos_created }}</span>
              <span>Repos updated: {{ importResult.repos_updated }}</span>
            </div>
            <ul
              v-if="importResult.warnings.length"
              class="import-warnings"
            >
              <li
                v-for="(w, i) in importResult.warnings"
                :key="i"
              >
                {{ w }}
              </li>
            </ul>
          </div>
        </div>
      </template>

      <template v-else-if="current === 'danger'">
        <p class="pane-lede">
          Emergency actions to bring the system back to a safe state. Use when backups are stuck or
          the system is in an inconsistent state.
        </p>

        <div class="danger-body">
          <div class="danger-info">
            <span class="danger-heading">Cancel all running backups</span>
            <span class="danger-desc">
              Cancels all running and pending backup operations and notifies connected agents to
              abort immediately. Schedules are left unchanged.
            </span>
          </div>
          <button
            class="btn btn-sm btn-danger"
            @click="showResetConfirm = true"
          >
            Reset
          </button>
        </div>

        <div
          v-if="resetResult"
          class="reset-result"
        >
          <span>Cancelled backups: {{ resetResult.cancelled_backups }}</span>
          <span>Agents notified: {{ resetResult.notified_agents }}</span>
        </div>
      </template>
    </SettingsRail>

    <!-- Regenerate Confirmation -->
    <BaseModal
      :open="showRegenConfirm"
      title="Regenerate SSH key"
      @close="showRegenConfirm = false"
    >
      <p class="warning-text">
        This will generate a new SSH keypair and invalidate the current key. All borg repository
        hosts will need to be updated with the new public key. The server's SSH agent switches to
        the new key at once, so agents sign with it from their next connection.
      </p>
      <p class="warning-text warning-bold">
        Existing SSH connections using the old key will stop working immediately.
      </p>
      <div
        v-if="regenError"
        class="form-error"
      >
        {{ regenError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showRegenConfirm = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="regenerating"
          @click="regenerateKey"
        >
          {{ regenerating ? 'Regenerating...' : 'Regenerate Key' }}
        </button>
      </template>
    </BaseModal>

    <BaseModal
      :open="showAdminRegenConfirm"
      title="Regenerate admin SSH key"
      @close="showAdminRegenConfirm = false"
    >
      <p class="warning-text">
        This will generate a new admin key and invalidate the current one. Deploy the new key to
        every agent host with <strong>Deploy SSH key</strong> on the agent's page.
      </p>
      <p class="warning-text warning-bold">
        Until then, deploying, starting, stopping and shutting down agents and SSH tunnels fail on
        hosts that do not accept the new key.
      </p>
      <div
        v-if="adminRegenError"
        class="form-error"
      >
        {{ adminRegenError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showAdminRegenConfirm = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="regeneratingAdmin"
          @click="regenerateAdminKey"
        >
          {{ regeneratingAdmin ? 'Regenerating...' : 'Regenerate Key' }}
        </button>
      </template>
    </BaseModal>

    <!-- Reset Confirmation -->
    <BaseModal
      :open="showResetConfirm"
      title="Reset system state"
      @close="showResetConfirm = false"
    >
      <p class="warning-text">This will immediately:</p>
      <ul class="reset-list">
        <li>Cancel all running and pending backup operations in the database</li>
        <li>Send abort signals to all currently connected agents</li>
      </ul>
      <p class="warning-text warning-bold">Schedules are left unchanged.</p>
      <div
        v-if="resetError"
        class="form-error"
      >
        {{ resetError }}
      </div>

      <template #footer>
        <button
          class="btn btn-ghost"
          @click="showResetConfirm = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="resetting"
          @click="resetSystem"
        >
          {{ resetting ? 'Resetting...' : 'Reset System' }}
        </button>
      </template>
    </BaseModal>
  </div>
</template>

<style scoped>
.page {
}

.warning-text {
  font-size: var(--fs-base);
  color: var(--text-secondary);
  margin-bottom: var(--space-5);
}

.warning-bold {
  font-weight: 600;
  color: var(--danger);
}

.ssh-keys {
  display: flex;
  flex-direction: column;
  gap: var(--space-8);
}

.ssh-key {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.config-io-section {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.config-io-row {
  display: flex;
  align-items: flex-start;
  gap: var(--space-6);
}

.config-io-label {
  flex-shrink: 0;
  width: 60px;
  font-size: var(--fs-base);
  font-weight: 500;
  color: var(--text-primary);
  padding-top: var(--space-3);
}

.config-io-controls {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: var(--space-5);
  flex-wrap: wrap;
}

.config-io-error {
  font-size: var(--fs-base);
  color: var(--danger);
}

.file-label {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  cursor: pointer;
}

.file-input-hidden {
  display: none;
}

.file-name {
  font-size: var(--fs-sm);
  color: var(--text-secondary);
}

.file-name.muted {
  color: var(--text-muted);
}

.import-result {
  margin-top: var(--space-4);
  padding: var(--space-5) 0 0;
  border-top: 1px solid var(--border);
  font-size: var(--fs-base);
}

.import-stats {
  display: flex;
  gap: var(--space-7);
  color: var(--text-secondary);
  flex-wrap: wrap;
}

.import-warnings {
  margin: var(--space-4) 0 0;
  padding-left: var(--space-7);
  color: var(--warning);
  font-size: var(--fs-sm);
}

.reset-result {
  display: flex;
  gap: var(--space-7);
  margin-top: var(--space-6);
  padding: var(--space-5) 0 0;
  border-top: 1px solid var(--border);
  font-size: var(--fs-base);
  color: var(--text-secondary);
  flex-wrap: wrap;
}

.reset-list {
  margin: var(--space-4) 0;
  padding-left: var(--space-7);
  font-size: var(--fs-base);
  color: var(--text-primary);

  & li {
    margin-bottom: var(--space-2);
  }
}
/* The Keep for table: a name per row, its value in a short box at the
   right, rows split by hairlines like every other list in a card. */
.retention-table {
  width: 100%;
  border-collapse: collapse;
}

.retention-table td {
  padding: var(--space-3) 0;
  border-top: 1px solid var(--border-subtle);
  font-size: var(--fs-sm);
  vertical-align: middle;
}

.retention-table tr:first-child td {
  border-top: none;
}

.retention-table label {
  cursor: help;
}

.retention-value {
  text-align: right;
  white-space: nowrap;
}

.retention-input {
  width: 5.5rem;
  padding-block: var(--space-2);
  text-align: right;
  font-variant-numeric: tabular-nums;
}

.retention-unit {
  display: inline-block;
  min-width: 3.75rem;
  margin-left: var(--space-3);
  color: var(--text-muted);
  font-size: var(--fs-xs);
}
</style>
