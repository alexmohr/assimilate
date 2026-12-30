<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue'
import { Folder, FolderPlus, Info } from '@lucide/vue'
import { createRepo, initRepo, testRepoConnection } from '../api/repos'
import type { TestRepoConnectionResponse } from '../api/repos'
import { listHostProviders, listRepoHosts } from '../api/repoHosts'
import type { RepoHost } from '../api/repoHosts'
import { createSshDirectory, listSshDirectory } from '../api/ssh'
import type { SshDirEntry } from '../api/ssh'
import { extractError } from '../utils/error'
import DocsLink from './DocsLink.vue'
import BaseModal from './BaseModal.vue'
import SshKeyDeployPanel from './SshKeyDeployPanel.vue'
import type { Repo, RepoWithStats } from '../types/repo'
import { PROVIDER_DOCS } from '../utils/docs'
import { PROVIDER_LABELS } from '../utils/hostProvider'
import { BORG_VERSION_LABELS, ENCRYPTION_MODES } from '../utils/borgVersion'
import type {
  BorgEncryption,
  HostProvider,
  ProviderPreset,
  RepoBorgVersion,
} from '../types/generated'

/**
 * Create-or-import dialog for a repository, including the remote folder
 * browser it uses to pick a path. Lifted out of `ReposView`, which also
 * carried an unreachable "edit" mode for it - repositories are edited from
 * their detail page.
 */

type CompressionType = 'lz4' | 'zstd' | 'none'

/** Which flow the dialog is in: adopt an existing repo, or init a new one. */
export type RepoDialogMode = 'import' | 'create'

interface RepoForm {
  provider: HostProvider
  name: string
  repo_path: string
  ssh_user: string
  ssh_host: string
  ssh_port: number
  passphrase: string
  compression: CompressionType
  borg_version: RepoBorgVersion
  encryption: BorgEncryption
}

interface SshTarget {
  label: string
  ssh_user: string
  ssh_host: string
  ssh_port: number
}

interface TestConnState {
  loading: boolean
  result: TestRepoConnectionResponse | null
}

interface BrowserState {
  path: string
  entries: SshDirEntry[]
  loading: boolean
  error: string | null
  showBrowser: boolean
}

const ROOT_PATH = '/'

const props = defineProps<{
  open: boolean
  mode: RepoDialogMode
  /** Existing repositories, used to offer their SSH targets for auto-fill. */
  repos: RepoWithStats[]
}>()

const emit = defineEmits<{
  close: []
  /** An import was accepted; the new row is optimistically added by the view. */
  imported: [repo: Repo]
  /** A repository was initialised; the caller should refetch. */
  created: []
}>()

const loading = ref(false)
const error = ref<string | null>(null)
const showDeployKey = ref(false)

const defaultRepoForm = (): RepoForm => ({
  provider: 'generic',
  name: '',
  repo_path: '',
  ssh_user: 'borg',
  ssh_host: '',
  ssh_port: 22,
  passphrase: '',
  compression: 'lz4',
  borg_version: '1',
  encryption: ENCRYPTION_MODES['1'].initial,
})

const form = reactive<RepoForm>(defaultRepoForm())

const testConn = reactive<TestConnState>({ loading: false, result: null })

const browser = reactive<BrowserState>({
  path: ROOT_PATH,
  entries: [],
  loading: false,
  error: null,
  showBrowser: false,
})

const folderModal = reactive({ open: false, name: '', error: null as string | null })

const sshTargets = computed<SshTarget[]>(() => {
  const seen = new Set<string>()
  const targets: SshTarget[] = []
  for (const repo of props.repos) {
    const label = `${repo.ssh_user}@${repo.ssh_host}:${repo.ssh_port}`
    if (!seen.has(label)) {
      seen.add(label)
      targets.push({
        label,
        ssh_user: repo.ssh_user,
        ssh_host: repo.ssh_host,
        ssh_port: repo.ssh_port,
      })
    }
  }
  return targets
})

const breadcrumbs = computed(() => {
  const parts = browser.path.split('/').filter(Boolean)
  const crumbs = [{ label: '/', path: '/' }]
  let acc = ''
  for (const part of parts) {
    acc += `/${part}`
    crumbs.push({ label: part, path: acc })
  }
  return crumbs
})

/**
 * The repositories already using the typed SSH login (host and user) that are
 * append-only. Append-only belongs to the login, so a repository added to it
 * is covered the moment its keys are installed - the dialog says so rather
 * than offering a switch it cannot honour.
 */
const appendOnlySiblings = computed<RepoWithStats[]>(() => {
  const host = form.ssh_host.trim()
  const user = form.ssh_user.trim()
  if (host === '' || user === '') return []
  return props.repos.filter(
    (r) => Boolean(r.append_only) && r.ssh_host === host && r.ssh_user === user,
  )
})

const sshReady = computed(() => form.ssh_host.trim().length > 0)

/** The presets the server offers; empty until loaded, which leaves only generic SSH. */
const presets = ref<ProviderPreset[]>([])
/** Every repository host, so a typed hostname that is one can lock the provider. */
const knownHosts = ref<RepoHost[]>([])

async function loadProviders(): Promise<void> {
  try {
    const [loadedPresets, loadedHosts] = await Promise.all([listHostProviders(), listRepoHosts()])
    presets.value = loadedPresets
    knownHosts.value = loadedHosts
  } catch {
    // Without presets the dialog is the generic form it always was.
    presets.value = []
    knownHosts.value = []
  }
}

const providerOptions = computed<{ provider: HostProvider; label: string }[]>(() =>
  presets.value.map((p) => ({ provider: p.provider, label: PROVIDER_LABELS[p.provider] })),
)

const preset = computed(() => presets.value.find((p) => p.provider === form.provider)?.defaults)

/** The provider of the host already registered under the typed hostname, if any. */
const knownHostProvider = computed<HostProvider | null>(() => {
  const host = form.ssh_host.trim()
  return knownHosts.value.find((h) => h.ssh_host === host)?.provider ?? null
})

/**
 * The provider the picker held before a known host locked it, given back when
 * the hostname moves off that host - otherwise the unlocked picker would keep
 * the known host's provider, and its locked port and path, for a host that
 * has nothing to do with it.
 */
let providerBeforeLock = form.provider

watch(knownHostProvider, (provider, previous) => {
  if (provider !== null) {
    if (previous === null) providerBeforeLock = form.provider
    form.provider = provider
  } else if (previous !== null) {
    form.provider = providerBeforeLock
  }
})

const remoteBorg = computed(() => preset.value?.remote_borg ?? null)
const deploysOverSftp = computed(() => preset.value?.key_deploy === 'sftp')
/** A provider (not generic SSH) that runs plain borg, which the hint above has nothing to say about. */
const providerIsFixed = computed(() => preset.value?.ssh_port != null)

/** Completes a bare account name into the provider's hostname. */
function completeHostname(): void {
  const suffix = preset.value?.hostname_suffix
  const host = form.ssh_host.trim()
  if (suffix && host.length > 0 && !host.endsWith(suffix)) form.ssh_host = `${host}${suffix}`
}

/** Fills the directory the provider keeps repositories in, unless a path is already typed. */
function applyProviderPath(): void {
  const base = preset.value?.base_path
  if (base && form.repo_path.trim().length === 0) form.repo_path = `${base}/`
}

watch(
  () => form.provider,
  () => {
    completeHostname()
    applyProviderPath()
  },
)

/**
 * The port of the repository host already registered under the typed
 * hostname, if any. A host has exactly one port, so a new repository on it
 * uses that one - the server refuses any other.
 */
const knownHostPort = computed<number | null>(() => {
  const host = form.ssh_host.trim()
  return props.repos.find((r) => r.ssh_host === host)?.ssh_port ?? null
})

/** The port the form cannot change: the existing host's, or the one the provider fixes. */
const lockedPort = computed<number | null>(
  () => knownHostPort.value ?? preset.value?.ssh_port ?? null,
)

/**
 * The port the field held before a known host locked it, given back when the
 * hostname moves off that host - otherwise the unlocked field would still hold
 * the known host's port for a host that has nothing to do with it.
 */
let portBeforeLock = form.ssh_port

watch(lockedPort, (port, previous) => {
  if (port !== null) {
    if (previous === null) portBeforeLock = form.ssh_port
    form.ssh_port = port
  } else if (previous !== null) {
    form.ssh_port = portBeforeLock
  }
})

watch(
  () => form.borg_version,
  (version) => {
    form.encryption = ENCRYPTION_MODES[version].initial
  },
)

const formValid = computed(
  () =>
    form.name.trim().length > 0 &&
    form.ssh_host.trim().length > 0 &&
    form.repo_path.trim().length > 0 &&
    form.passphrase.length > 0,
)

const autocompleteEntries = ref<SshDirEntry[]>([])
const showAutocomplete = ref(false)
let autocompleteTimer: ReturnType<typeof setTimeout> | null = null
let hideAutocompleteTimer: ReturnType<typeof setTimeout> | null = null

function onPathInput(): void {
  if (autocompleteTimer) clearTimeout(autocompleteTimer)
  autocompleteTimer = setTimeout(() => {
    autocompleteTimer = null
    fetchAutocomplete()
    syncBrowserToPath()
  }, 300)
}

/**
 * Both timers outlive the component otherwise: the debounce fires an
 * `/ssh/list-dir` request 300ms after the last keystroke, so closing the
 * dialog right after typing a path issued an SSH directory listing on behalf
 * of a dialog that no longer exists - and, in tests, landed that request in
 * whichever case happened to be running when it fired. The blur timer is the
 * same story with a shorter fuse: it reopens nothing, but it mutates state on
 * an unmounted dialog.
 */
onBeforeUnmount(() => {
  if (autocompleteTimer) clearTimeout(autocompleteTimer)
  if (hideAutocompleteTimer) clearTimeout(hideAutocompleteTimer)
  autocompleteTimer = null
  hideAutocompleteTimer = null
})

function syncBrowserToPath(): void {
  if (!browser.showBrowser || !sshReady.value) return
  const pathValue = form.repo_path.trim()
  if (pathValue.endsWith('/') || pathValue === ROOT_PATH) {
    const dir = pathValue === ROOT_PATH ? ROOT_PATH : pathValue.replace(/\/+$/, '')
    if (dir !== browser.path) {
      browseDir(dir || '/')
    }
  }
}

async function fetchAutocomplete(): Promise<void> {
  if (!sshReady.value || !form.repo_path.trim()) {
    autocompleteEntries.value = []
    showAutocomplete.value = false
    return
  }
  const pathValue = form.repo_path.trim()
  const parentDir = pathValue.includes('/')
    ? pathValue.substring(0, pathValue.lastIndexOf('/')) || '/'
    : '/'
  try {
    const res = await listSshDirectory({
      ssh_host: form.ssh_host.trim(),
      ssh_user: form.ssh_user.trim(),
      ssh_port: form.ssh_port,
      path: parentDir,
    })
    if (!res.error && res.entries) {
      const prefix = pathValue.substring(pathValue.lastIndexOf('/') + 1).toLowerCase()
      autocompleteEntries.value = res.entries.filter(
        (e) => e.is_dir && e.name.toLowerCase().startsWith(prefix),
      )
      showAutocomplete.value = autocompleteEntries.value.length > 0
    } else {
      autocompleteEntries.value = []
      showAutocomplete.value = false
    }
  } catch {
    autocompleteEntries.value = []
    showAutocomplete.value = false
  }
}

function selectAutocomplete(entry: SshDirEntry): void {
  const pathValue = form.repo_path.trim()
  const parentDir = pathValue.substring(0, pathValue.lastIndexOf('/')) || ''
  form.repo_path = parentDir === ROOT_PATH ? `/${entry.name}` : `${parentDir}/${entry.name}`
  showAutocomplete.value = false
  autocompleteEntries.value = []
}

function hideAutocomplete(): void {
  if (hideAutocompleteTimer) clearTimeout(hideAutocompleteTimer)
  hideAutocompleteTimer = setTimeout(() => {
    hideAutocompleteTimer = null
    showAutocomplete.value = false
  }, 200)
}

function createFolder(): void {
  folderModal.name = ''
  folderModal.error = null
  folderModal.open = true
}

async function confirmCreateFolder(): Promise<void> {
  const name = folderModal.name.trim()
  if (!name) {
    folderModal.error = 'Folder name is required.'
    return
  }
  const newPath = browser.path === ROOT_PATH ? `/${name}` : `${browser.path}/${name}`
  try {
    await createSshDirectory({
      ssh_host: form.ssh_host.trim(),
      ssh_user: form.ssh_user.trim(),
      ssh_port: form.ssh_port,
      path: newPath,
    })
    folderModal.open = false
    await browseDir(newPath)
  } catch (e: unknown) {
    folderModal.error = extractError(e)
  }
}

function applySshTarget(event: Event): void {
  const value = (event.target as HTMLSelectElement).value
  if (!value) return
  const target = sshTargets.value.find((t) => t.label === value)
  if (target) {
    form.ssh_user = target.ssh_user
    form.ssh_host = target.ssh_host
    form.ssh_port = target.ssh_port
  }
}

async function browseDir(path: string): Promise<void> {
  if (!sshReady.value) return
  browser.loading = true
  browser.error = null
  browser.showBrowser = true
  try {
    const res = await listSshDirectory({
      ssh_host: form.ssh_host.trim(),
      ssh_user: form.ssh_user.trim(),
      ssh_port: form.ssh_port,
      path,
    })
    if (res.error) {
      browser.error = res.error
    } else {
      browser.path = res.path
      browser.entries = res.entries.filter((e) => e.is_dir)
      form.repo_path = res.path
    }
  } catch (e: unknown) {
    browser.error = extractError(e)
  } finally {
    browser.loading = false
  }
}

function navigateTo(path: string): void {
  browseDir(path)
}

function navigateUp(): void {
  const parent = browser.path.replace(/\/[^/]+\/?$/, '') || '/'
  browseDir(parent)
}

function selectDir(entry: SshDirEntry): void {
  if (entry.is_dir) {
    const base = browser.path.endsWith('/') ? browser.path.slice(0, -1) : browser.path
    const next = base === '' ? `/${entry.name}` : `${base}/${entry.name}`
    browseDir(next)
  }
}

/**
 * The provider to send, left out for a generic host so the request is what it
 * always was and an existing host keeps whatever provider it has.
 */
function providerField(): { provider?: HostProvider } {
  return form.provider === 'generic' ? {} : { provider: form.provider }
}

async function submit(): Promise<void> {
  loading.value = true
  error.value = null
  try {
    if (props.mode === 'import') {
      const repo = await createRepo({
        ...providerField(),
        name: form.name.trim(),
        repo_path: form.repo_path.trim(),
        ssh_user: form.ssh_user.trim(),
        ssh_host: form.ssh_host.trim(),
        ssh_port: form.ssh_port,
        passphrase: form.passphrase,
        compression: form.compression,
      })
      emit('imported', repo)
      emit('close')
      return
    }
    await initRepo({
      ...providerField(),
      name: form.name.trim(),
      repo_path: form.repo_path.trim(),
      ssh_user: form.ssh_user.trim(),
      ssh_host: form.ssh_host.trim(),
      ssh_port: form.ssh_port,
      passphrase: form.passphrase,
      encryption: form.encryption,
      compression: form.compression,
    })
    emit('created')
    emit('close')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    loading.value = false
  }
}

/** Why the borg found on the tested host cannot be used, if it cannot. */
const unusableBorg = computed(() =>
  testConn.result?.borg_installed ? (testConn.result.error ?? null) : null,
)

async function testConnection(): Promise<void> {
  testConn.loading = true
  testConn.result = null
  try {
    testConn.result = await testRepoConnection({
      ssh_host: form.ssh_host.trim(),
      ssh_user: form.ssh_user.trim(),
      ssh_port: form.ssh_port,
      ...providerField(),
    })
  } catch (e: unknown) {
    testConn.result = { ssh_ok: false, borg_installed: false, error: extractError(e) }
  } finally {
    testConn.loading = false
  }
}

/** Called by the view each time it opens the dialog, so no state carries over. */
function reset(): void {
  error.value = null
  showDeployKey.value = false
  testConn.result = null
  browser.path = ROOT_PATH
  browser.entries = []
  browser.error = null
  browser.showBrowser = false
  Object.assign(form, defaultRepoForm())
  // The unlock watchers fire after this and give back what a known host last
  // locked, which belongs to the previous opening, not to this one.
  providerBeforeLock = form.provider
  portBeforeLock = form.ssh_port
  void loadProviders()
}

defineExpose({ reset })
</script>

<template>
  <BaseModal
    :open="open"
    size="lg"
    :docs="mode === 'create' ? 'repositoryCreate' : 'repositoryImport'"
    @close="emit('close')"
  >
    <template #header="{ titleId }">
      <h2
        :id="titleId"
        class="modal-title"
      >
        <template v-if="mode === 'create'">Create Repository</template>
        <template v-else>Import Repository</template>
      </h2>
    </template>
    <div class="form-grid">
      <!-- Name field -->
      <div class="field field-full">
        <label class="field-label">Name <span class="required">*</span></label>
        <input
          v-model="form.name"
          class="input"
          placeholder="e.g. inhouse-backups"
        />
        <span class="field-hint">A short identifier for this storage target</span>
      </div>

      <div
        v-if="providerOptions.length > 0"
        class="field field-full"
      >
        <div class="field-label-row field-label-row--tight">
          <label
            class="field-label"
            for="repo-provider"
            >Provider</label
          >
          <DocsLink :topic="PROVIDER_DOCS[form.provider]" />
        </div>
        <select
          id="repo-provider"
          v-model="form.provider"
          class="input"
          :disabled="knownHostProvider !== null"
        >
          <option
            v-for="option in providerOptions"
            :key="option.provider"
            :value="option.provider"
          >
            {{ option.label }}
          </option>
        </select>
        <span
          v-if="knownHostProvider !== null"
          class="field-hint"
        >
          Set on the existing repository host.
        </span>
        <span
          v-else-if="remoteBorg !== null"
          class="field-hint"
        >
          Runs <code class="mono">{{ remoteBorg }}</code> on the remote side (<code class="mono"
            >--remote-path</code
          >)<template v-if="deploysOverSftp">, and the key is deployed over SFTP</template>.
        </span>
        <span
          v-else-if="providerIsFixed"
          class="field-hint"
        >
          Runs plain <code class="mono">borg</code> on the remote side<template
            v-if="!deploysOverSftp"
            >, and the key is deployed over the shell</template
          >.
        </span>
      </div>

      <!-- SSH params -->
      <div
        v-if="sshTargets.length > 0"
        class="field field-full"
      >
        <label class="field-label">Fill SSH from existing</label>
        <select
          class="input"
          @change="applySshTarget"
        >
          <option value="">-- Select to auto-fill --</option>
          <option
            v-for="t in sshTargets"
            :key="t.label"
            :value="t.label"
          >
            {{ t.label }}
          </option>
        </select>
      </div>

      <div class="field">
        <label class="field-label">SSH user</label>
        <input
          v-model="form.ssh_user"
          class="input mono"
          placeholder="borg"
        />
      </div>
      <div class="field">
        <label class="field-label">SSH host <span class="required">*</span></label>
        <input
          v-model="form.ssh_host"
          class="input mono"
          placeholder="backup.example.com"
          @blur="completeHostname"
        />
      </div>
      <div class="field field-narrow">
        <label class="field-label">SSH port</label>
        <input
          v-model.number="form.ssh_port"
          class="input"
          type="number"
          min="1"
          max="65535"
          :disabled="lockedPort !== null"
        />
        <span
          v-if="knownHostPort !== null"
          class="field-hint"
        >
          Set on the existing repository host.
        </span>
        <span
          v-else-if="lockedPort !== null"
          class="field-hint"
        >
          Fixed by the provider.
        </span>
      </div>

      <!-- Test & Deploy SSH Key -->
      <div class="field field-full">
        <div class="ssh-actions">
          <button
            class="btn btn-sm btn-ghost"
            :disabled="testConn.loading || !sshReady"
            @click="testConnection"
          >
            {{ testConn.loading ? 'Testing...' : 'Test Connection' }}
          </button>
          <button
            class="btn btn-sm btn-ghost"
            :disabled="!sshReady"
            @click="showDeployKey = !showDeployKey"
          >
            {{ showDeployKey ? '\u2212 Deploy Key' : '+ Deploy Key' }}
          </button>
          <span
            v-if="testConn.result"
            class="deploy-result"
            :class="testConn.result.ssh_ok && !unusableBorg ? 'result-ok' : 'result-warn'"
          >
            <template v-if="unusableBorg">SSH OK, but {{ unusableBorg }}</template>
            <template v-else-if="testConn.result.ssh_ok && testConn.result.borg_installed"
              >SSH OK, borg {{ testConn.result.borg_version }}</template
            >
            <template v-else-if="testConn.result.ssh_ok">SSH OK, borg not found</template>
            <template v-else>{{ testConn.result.error ?? 'Connection failed' }}</template>
          </span>
        </div>

        <SshKeyDeployPanel
          v-if="showDeployKey"
          :ssh-host="form.ssh_host"
          :ssh-user="form.ssh_user"
          :ssh-port="form.ssh_port"
          :key-deploy="preset?.key_deploy"
        />
      </div>
    </div>

    <!-- Folder Browser / Repo Path -->
    <div class="browser-section">
      <div class="browser-header">
        <label class="field-label">Repo path <span class="required">*</span></label>
        <div class="browser-path-row">
          <div class="path-autocomplete-wrapper">
            <input
              v-model="form.repo_path"
              class="input mono"
              placeholder="/backup/repos/myhost"
              @input="onPathInput"
              @blur="hideAutocomplete"
            />
            <div
              v-if="showAutocomplete"
              class="autocomplete-dropdown"
            >
              <div
                v-for="entry in autocompleteEntries"
                :key="entry.name"
                class="autocomplete-item"
                @mousedown.prevent="selectAutocomplete(entry)"
              >
                <Folder :size="14" />
                <span>{{ entry.name }}</span>
              </div>
            </div>
          </div>
          <button
            class="btn btn-sm btn-ghost"
            :disabled="!sshReady || browser.loading"
            @click="browseDir(form.repo_path || '/')"
          >
            {{ browser.loading ? 'Loading...' : 'Browse' }}
          </button>
        </div>
      </div>

      <div
        v-if="browser.showBrowser"
        class="browser-panel"
      >
        <!-- Breadcrumbs -->
        <div class="path-crumbs">
          <button
            v-for="(crumb, i) in breadcrumbs"
            :key="crumb.path"
            type="button"
            class="crumb"
            :class="{ 'crumb-root': i === 0, 'crumb-last': i === breadcrumbs.length - 1 }"
            @click="i < breadcrumbs.length - 1 && navigateTo(crumb.path)"
          >
            {{ crumb.label }}
          </button>
          <button
            v-if="mode === 'create'"
            class="btn btn-xs btn-ghost browser-mkdir-btn"
            :disabled="!sshReady"
            @click="createFolder"
          >
            <FolderPlus :size="14" />
            New folder
          </button>
        </div>

        <div
          v-if="browser.error"
          class="browser-error"
        >
          {{ browser.error }}
        </div>

        <div
          v-else
          class="browser-list"
        >
          <!-- Parent directory -->
          <div
            v-if="browser.path !== '/'"
            class="browser-entry browser-entry-dir"
            @click="navigateUp"
          >
            <Folder :size="14" />
            <span class="entry-name">..</span>
          </div>
          <!-- Entries (directories only) -->
          <div
            v-for="entry in browser.entries"
            :key="entry.name"
            class="browser-entry browser-entry-dir"
            @click="selectDir(entry)"
          >
            <Folder :size="14" />
            <span class="entry-name">{{ entry.name }}</span>
          </div>
        </div>
      </div>
    </div>

    <!-- Remaining form fields -->
    <div class="form-grid form-grid-below">
      <div class="field field-full">
        <label class="field-label">Passphrase <span class="required">*</span></label>
        <input
          v-model="form.passphrase"
          class="input"
          type="password"
          placeholder="Repository encryption passphrase"
        />
      </div>

      <div
        v-if="mode === 'create'"
        class="field field-full"
      >
        <label
          class="field-label"
          for="repo-borg-version"
          >Borg version</label
        >
        <select
          id="repo-borg-version"
          v-model="form.borg_version"
          class="input"
        >
          <option
            v-for="(label, version) in BORG_VERSION_LABELS"
            :key="version"
            :value="version"
          >
            {{ label }}
          </option>
        </select>
        <span
          v-if="form.borg_version === '2'"
          class="field-hint"
        >
          Borg 2 is a beta: use it for trying it out, not for your only backup. The server, the
          repository host and every host that backs up here need it next to borg 1.x, and some
          features are not available.
          <a
            href="/docs/borg-2/"
            target="_blank"
            rel="noopener"
            >What works with borg 2</a
          >
        </span>
      </div>

      <div
        v-if="mode === 'create'"
        class="field"
      >
        <label class="field-label">Encryption <span class="required">*</span></label>
        <select
          v-model="form.encryption"
          class="input"
        >
          <option
            v-for="encryption in ENCRYPTION_MODES[form.borg_version].modes"
            :key="encryption"
            :value="encryption"
          >
            {{ encryption }}
          </option>
        </select>
      </div>

      <div class="field">
        <label class="field-label">Compression</label>
        <select
          v-model="form.compression"
          class="input"
        >
          <option value="lz4">lz4</option>
          <option value="zstd">zstd</option>
          <option value="none">none</option>
        </select>
      </div>
    </div>

    <div
      v-if="appendOnlySiblings.length > 0"
      class="callout callout--info"
    >
      <Info :size="16" />
      <p>
        <template v-if="mode === 'create'">
          Assimilate restricts the server key on <strong>{{ form.ssh_host.trim() }}</strong> after
          initializing;
        </template>
        <template
          v-for="(sibling, index) in appendOnlySiblings"
          :key="sibling.id"
          ><span class="mono">{{ sibling.name }}</span
          ><template v-if="index < appendOnlySiblings.length - 1">, </template
          ><template v-else>{{ ' ' }}</template></template
        >already {{ appendOnlySiblings.length === 1 ? 'uses' : 'use' }} this login so
        {{ appendOnlySiblings.length === 1 ? 'it is' : 'they are' }} append-only too.
      </p>
    </div>

    <div
      v-if="error"
      class="form-error"
    >
      {{ error }}
    </div>

    <template #footer>
      <button
        class="btn btn-ghost"
        @click="emit('close')"
      >
        Cancel
      </button>
      <button
        class="btn btn-primary"
        :disabled="loading || !formValid"
        @click="submit"
      >
        <template v-if="loading"> Saving... </template>
        <template v-else-if="mode === 'create'"> Create Repo </template>
        <template v-else> Import Repo </template>
      </button>
    </template>
  </BaseModal>

  <BaseModal
    :open="folderModal.open"
    title="New folder"
    size="sm"
    @close="folderModal.open = false"
  >
    <form
      class="folder-modal-form"
      @submit.prevent="confirmCreateFolder"
    >
      <label
        for="folder-name-input"
        class="field-label"
        >Folder name</label
      >
      <input
        id="folder-name-input"
        v-model="folderModal.name"
        class="input"
        type="text"
        placeholder="my-backups"
        autofocus
      />
      <p
        v-if="folderModal.error"
        class="folder-modal-error"
      >
        {{ folderModal.error }}
      </p>
    </form>
    <template #footer>
      <button
        class="btn btn-ghost"
        type="button"
        @click="folderModal.open = false"
      >
        Cancel
      </button>
      <button
        class="btn btn-primary"
        type="button"
        @click="confirmCreateFolder"
      >
        Create
      </button>
    </template>
  </BaseModal>
</template>

<style scoped>
.form-grid-below {
  margin-top: var(--space-7);
  border-top: 1px solid var(--border);
  padding-top: var(--space-6);
}

.ssh-actions {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  flex-wrap: wrap;
}

.result-warn {
  color: var(--text-muted);
}

.browser-section {
  margin-top: var(--space-7);
  border-top: 1px solid var(--border);
  padding-top: var(--space-6);
}

.browser-header {
  margin-bottom: var(--space-5);
}

.browser-path-row {
  display: flex;
  gap: var(--space-4);
  margin-top: var(--space-3);
}

.browser-path-row .path-autocomplete-wrapper {
  flex: 1;
}

.browser-path-row .path-autocomplete-wrapper .input {
  width: 100%;
}

.path-autocomplete-wrapper {
  position: relative;
  flex: 1;
}

.autocomplete-dropdown {
  position: absolute;
  top: 100%;
  left: 0;
  right: 0;
  z-index: 60;
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  box-shadow: var(--shadow-lg);
  max-height: 160px;
  overflow-y: auto;
  margin-top: 2px;
}

.autocomplete-item {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: var(--space-3) var(--space-5);
  font-size: var(--fs-sm);
  font-family: var(--mono);
  color: var(--text-secondary);
  cursor: pointer;
}

.autocomplete-item:hover {
  background: var(--bg-hover);
  color: var(--text-primary);
}

.browser-panel {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: hidden;
}

.browser-mkdir-btn {
  margin-left: auto;
  display: flex;
  align-items: center;
  gap: var(--space-2);
  font-size: var(--fs-xs);
}

.browser-error {
  padding: var(--space-5);
  color: var(--danger);
  font-size: var(--fs-sm);
}

.browser-list {
  max-height: 200px;
  overflow-y: auto;
}

.browser-entry {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: var(--space-3) var(--space-5);
  font-size: var(--fs-sm);
  color: var(--text-muted);
  border-bottom: 1px solid var(--border-subtle);
  cursor: default;
}

.browser-entry:last-child {
  border-bottom: none;
}

.browser-entry-dir {
  cursor: pointer;
  color: var(--text-secondary);
}

.browser-entry-dir:hover {
  background: var(--bg-hover);
  color: var(--text-primary);
}

.entry-name {
  font-family: var(--mono);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.folder-modal-form {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.folder-modal-error {
  font-size: var(--fs-base);
  color: var(--danger);
  margin: 0;
}
</style>
