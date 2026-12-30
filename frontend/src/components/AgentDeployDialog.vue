<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, reactive, computed, onMounted } from 'vue'
import { ArrowRight, Upload, KeyRound, CheckCircle } from '@lucide/vue'
import type { DeployAgentRequest } from '../api/agents'
import { useAgentDeploy } from '../composables/useAgentDeploy'
import { useEscapeKey } from '../composables/useEscapeKey'
import { manualUpgradeCommand } from '../utils/installCommand'
import AgentDeployProgress from './AgentDeployProgress.vue'
import BaseDisclosure from './BaseDisclosure.vue'
import BaseModal from './BaseModal.vue'
import CommandBlock from './CommandBlock.vue'
import ModalFormActions from './ModalFormActions.vue'

const props = defineProps<{
  hostname: string
  /** Disambiguates `hostname` when it is shared by more than one agent. */
  domain?: string | null
  agentVersion: string | null
  /** The version installable from the server, when known - drives the version-transition summary. */
  availableVersion?: string | null
  lastSshUser?: string | null
  /**
   * The user may only deploy to the SSH destination recorded for the agent,
   * as anyone but an admin: they cannot choose the SSH host, user or port,
   * and the agent keeps the server URL its unit already sets.
   */
  recordedDestinationOnly?: boolean
  /** The SSH host in the agent's power settings, which a recorded deploy uses. */
  recordedSshHost?: string | null
  /** The SSH port for `recordedSshHost`. */
  recordedSshPort?: number | null
  /**
   * Reinstall even though the agent already reports the latest version -
   * for a host that was reimaged or otherwise lost its installation.
   */
  forceRedeploy?: boolean
}>()

const emit = defineEmits<{
  close: []
  deployed: [version: string | null]
}>()

const visible = ref(true)

useEscapeKey(visible, close)

const isRedeploy = computed(() => props.forceRedeploy === true)
const isUpgrade = computed(() => !isRedeploy.value && props.agentVersion !== null)
// A build can be newer without the semantic version string changing (a dev
// server compared by commit count) - the arrow-to-version layout only makes
// sense when the two strings actually differ.
const showAvailableVersion = computed(
  () => !!props.availableVersion && props.availableVersion !== props.agentVersion,
)

// The deploy runs on the server; the dialog only follows it. Reopening the
// dialog picks a running or recent one up again.
const {
  status: deployStatus,
  starting: deployStarting,
  error: deployError,
  ...deploy
} = useAgentDeploy(
  () => props.hostname,
  () => props.domain,
  (version) => emit('deployed', version),
)

/**
 * The command that installs the server's agent build on the host by hand,
 * downloading it from GitHub, for a host the server cannot reach over SSH.
 * Only for an agent that is already installed: a first install needs a token,
 * which the Add agent dialog's install command enrolls for.
 */
const manualCommand = computed(() =>
  (isUpgrade.value || isRedeploy.value) && props.availableVersion
    ? manualUpgradeCommand(props.availableVersion)
    : null,
)

const deployForm = reactive({
  ssh_host: '',
  ssh_user: 'root',
  ssh_port: 22,
  ssh_password: '',
  server_url: '',
})

/**
 * Where a deploy restricted to the recorded destination goes: the power
 * settings' SSH host and port when set, otherwise the registered hostname on
 * port 22, as the user the agent was last deployed as. `null` while nobody has
 * deployed the agent over SSH yet - an admin has to, first.
 */
const recordedDestination = computed(() => {
  if (!props.lastSshUser) return null
  return props.recordedSshHost
    ? { host: props.recordedSshHost, port: props.recordedSshPort ?? 22, user: props.lastSshUser }
    : { host: props.hostname, port: 22, user: props.lastSshUser }
})

const canSubmit = computed(() =>
  props.recordedDestinationOnly
    ? recordedDestination.value !== null
    : !!deployForm.ssh_host && !!deployForm.server_url,
)

onMounted(() => {
  deployForm.ssh_host = props.hostname
  deployForm.ssh_user = props.lastSshUser || 'root'
  deployForm.server_url = window.location.origin
  void deploy.resume()
})

function dialogTitle(): string {
  if (isRedeploy.value) return 'Redeploy'
  return props.agentVersion ? 'Upgrade' : 'Deploy'
}

function submittingLabel(): string {
  return isRedeploy.value ? 'Redeploying...' : 'Deploying...'
}

function submitLabel(): string {
  if (isRedeploy.value) return 'Redeploy Agent'
  if (isUpgrade.value) {
    return showAvailableVersion.value ? `Upgrade to ${props.availableVersion}` : 'Upgrade Agent'
  }
  return 'Deploy Agent'
}

/**
 * Where the deploy goes: the recorded destination, keeping the host's server
 * URL, for a user restricted to it, otherwise what the form says.
 */
function deployTarget(): Omit<DeployAgentRequest, 'ssh_password' | 'force'> {
  const destination = recordedDestination.value
  if (props.recordedDestinationOnly && destination) {
    return { ssh_host: destination.host, ssh_user: destination.user, ssh_port: destination.port }
  }
  return {
    ssh_host: deployForm.ssh_host.trim(),
    ssh_user: deployForm.ssh_user.trim(),
    ssh_port: deployForm.ssh_port,
    server_url: deployForm.server_url.trim(),
  }
}

async function submitDeploy(): Promise<void> {
  await deploy.start({
    ...deployTarget(),
    ssh_password: deployForm.ssh_password || undefined,
    force: isRedeploy.value || undefined,
  })
}

/** Closes the dialog, dismissing a finished deploy's result on the way out. */
function close(): void {
  if (deployStatus.value?.state !== 'running') void deploy.dismiss()
  emit('close')
}
</script>

<template>
  <BaseModal
    :open="true"
    size="lg"
    docs="agentDeploy"
    @close="close"
  >
    <template #header="{ titleId }">
      <h2
        :id="titleId"
        class="modal-title"
      >
        {{ dialogTitle() }} Agent &mdash; {{ hostname }}
      </h2>
    </template>
    <div
      v-if="isUpgrade && deployStatus?.state !== 'succeeded'"
      class="upgrade-hero"
    >
      <div class="hero-version">
        <span class="group-label">Installed</span>
        <span class="value mono">{{ agentVersion }}</span>
      </div>
      <template v-if="showAvailableVersion">
        <span class="hero-arrow">
          <ArrowRight :size="16" />
        </span>
        <div class="hero-version">
          <span class="group-label">{{
            deployStatus?.state === 'running' ? 'Upgrading to' : 'Available'
          }}</span>
          <span class="value value--next mono">{{ availableVersion }}</span>
        </div>
      </template>
      <span
        v-else-if="availableVersion"
        class="hero-note"
        >A newer build is available.</span
      >
    </div>
    <template v-if="deployStatus === null">
      <template v-if="isRedeploy">
        <p class="deploy-info">
          Reinstall the agent binary and systemd service on this host over SSH — useful after the
          machine was reimaged or the installation was otherwise lost. The agent already reports
          version <span class="mono">{{ agentVersion }}</span>; this does not change which version
          is expected to run.
        </p>
      </template>
      <ul
        v-if="isRedeploy || isUpgrade"
        class="icon-list"
      >
        <li>
          <Upload :size="14" />
          <span v-if="isRedeploy"
            >The binary is re-uploaded over SSH and the <code>assimilate-agent</code> service is
            reinstalled and restarted.</span
          >
          <span v-else
            >The new binary is uploaded over SSH and the <code>assimilate-agent</code> service is
            restarted.</span
          >
        </li>
        <li>
          <KeyRound :size="14" />
          <span>A new agent token is generated and written to a file only root can read.</span>
        </li>
        <li>
          <CheckCircle :size="14" />
          <span>Schedules, repositories and existing archives are untouched.</span>
        </li>
      </ul>
      <template v-else>
        <p class="deploy-info">
          Upload and install the agent binary on the target machine via SSH. Sudo is used
          automatically if available; if you provide an SSH password it is also used for sudo.
        </p>
        <p class="deploy-note">
          This will also install and enable the <code>assimilate-agent</code> systemd service on the
          target machine.
        </p>
      </template>

      <template v-if="recordedDestinationOnly">
        <p
          v-if="recordedDestination"
          class="deploy-info deploy-recorded-destination"
        >
          Deploys to
          <span class="mono"
            >{{ recordedDestination.user }}@{{ recordedDestination.host }}:{{
              recordedDestination.port
            }}</span
          >, the SSH destination recorded for this agent, and keeps the server URL its service
          already uses. Only an admin can choose another SSH host, user or port, or change the
          server URL.
        </p>
        <p
          v-else
          class="deploy-note deploy-needs-admin"
        >
          This agent has not been deployed over SSH yet. An admin has to deploy it first, choosing
          its SSH host, user and server URL; after that you can upgrade it here.
        </p>
      </template>
      <div
        v-else
        class="field"
      >
        <label class="field-label">SSH host <span class="required">*</span></label>
        <input
          v-model="deployForm.ssh_host"
          class="input mono"
          placeholder="e.g. 192.168.1.10"
        />
      </div>
      <div
        v-if="!recordedDestinationOnly"
        class="field-row"
      >
        <div class="field">
          <label class="field-label">SSH user</label>
          <input
            v-model="deployForm.ssh_user"
            class="input mono"
            placeholder="root"
          />
        </div>
        <div class="field field-narrow">
          <label class="field-label">SSH port</label>
          <input
            v-model.number="deployForm.ssh_port"
            class="input"
            type="number"
            min="1"
            max="65535"
          />
        </div>
      </div>
      <div
        v-if="!recordedDestinationOnly || recordedDestination"
        class="field"
      >
        <label class="field-label">SSH password</label>
        <input
          v-model="deployForm.ssh_password"
          class="input mono"
          type="password"
          placeholder="Leave empty to use SSH key"
        />
        <span class="field-hint"
          >Optional — authenticate with password instead of the server's SSH key</span
        >
      </div>
      <div
        v-if="!recordedDestinationOnly"
        class="field"
      >
        <label class="field-label">Server URL <span class="required">*</span></label>
        <input
          v-model="deployForm.server_url"
          class="input mono"
          placeholder="http://your-server:8080"
        />
        <span class="field-hint">The URL the agent will connect to</span>
        <span class="field-hint">
          Hosts with an enabled SSH tunnel automatically use that tunnel instead.
        </span>
      </div>
      <p class="field-hint deploy-unit-note">
        A host that already has an <code>assimilate-agent</code> service keeps its unit: its own
        settings stay, the binary goes where the unit starts it from, and only
        <code>BORG_SERVER_URL</code>, <code>BORG_SERVER_KEY</code>, <code>BORG_HOSTNAME</code> and
        the token file are set. A host without one gets the default unit, with the binary at
        <code>/usr/local/bin/assimilate-agent</code>.
      </p>
      <BaseDisclosure
        v-if="manualCommand"
        title="Manual command"
        class="deploy-manual"
      >
        <div class="deploy-manual-body">
          <p class="field-hint">
            Run this on the host instead, for example when the server cannot reach it over SSH. It
            downloads agent <span class="mono">{{ availableVersion }}</span> for the host's
            architecture from the GitHub release, checks it against the release's
            <code>SHA256SUMS</code>, installs it to <code>/usr/local/bin/assimilate-agent</code> and
            restarts the service. The agent keeps its token and its unit.
          </p>
          <CommandBlock
            :text="manualCommand"
            test-id="manual-upgrade-command"
          />
          <p class="field-hint">
            A unit that starts the agent from another path needs the binary there instead:
            <code>systemctl cat assimilate-agent</code> shows its <code>ExecStart=</code>.
          </p>
        </div>
      </BaseDisclosure>
    </template>

    <template v-else-if="deployStatus.state === 'succeeded'">
      <div class="token-notice">
        <template v-if="deployStatus.skipped">
          <p class="deploy-skipped-msg">
            Already on {{ deployStatus.available_version }}. Nothing was changed and the token was
            not rotated.
          </p>
        </template>
        <template v-else>
          <p class="deploy-success-msg">
            {{
              isRedeploy
                ? 'Agent redeployed successfully.'
                : isUpgrade
                  ? `Upgraded to ${deployStatus.available_version ?? 'the latest version'}.`
                  : 'Agent deployed and service started successfully.'
            }}
          </p>
          <p
            v-if="deployStatus.available_version"
            class="deploy-version-info"
          >
            {{
              isRedeploy
                ? `${hostname} is running the reinstalled agent and has reconnected.`
                : isUpgrade
                  ? `${hostname} is running the new agent and has reconnected.`
                  : `Deployed version: ${deployStatus.available_version}`
            }}
          </p>
          <p class="deploy-version-info">
            The agent runs with a new token, which the deploy wrote to a file on the host that only
            root can read. It is never shown.
          </p>
        </template>
      </div>
    </template>
    <template v-else>
      <AgentDeployProgress
        :steps="deployStatus.steps"
        :state="deployStatus.state"
      />
    </template>

    <template #footer>
      <!-- The error belongs in the footer, not under the form: a long form
           scrolls in the body, which would leave the failure off-screen next
           to the button that caused it. `ModalFormActions` owns that row, so
           a later change to it (an aria-live region, say) reaches this dialog
           too. -->
      <ModalFormActions
        v-if="deployStatus === null"
        :submitting="deployStarting"
        :disabled="!canSubmit"
        :error="deployError"
        :submit-label="submitLabel()"
        :submitting-label="submittingLabel()"
        type="button"
        @cancel="close"
        @confirm="submitDeploy"
      />
      <template v-else-if="deployStatus.state === 'succeeded'">
        <button
          class="btn btn-primary"
          @click="close"
        >
          Done
        </button>
      </template>
      <template v-else>
        <div
          v-if="deployStatus.error ?? deployError"
          class="form-error"
        >
          {{ deployStatus.error ?? deployError }}
        </div>
        <button
          class="btn btn-ghost"
          @click="close"
        >
          Close
        </button>
        <button
          v-if="deployStatus.state === 'failed'"
          class="btn btn-primary"
          @click="deploy.dismiss"
        >
          Try again
        </button>
      </template>
    </template>
  </BaseModal>
</template>

<style scoped>
.deploy-info {
  font-size: var(--fs-base);
  color: var(--text-muted);
  margin-bottom: var(--space-4);
}

.deploy-note {
  font-size: var(--fs-sm);
  color: var(--text-muted);
  background: var(--bg-input);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: var(--space-4) var(--space-5);
  margin-bottom: var(--space-6);
}

.deploy-note code {
  font-size: var(--fs-xs);
  background: var(--bg-card);
  padding: var(--space-1) var(--space-2);
  border-radius: var(--radius-sm);
}

.upgrade-hero {
  display: flex;
  align-items: center;
  gap: var(--space-6);
  background: var(--accent-subtle);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  padding: var(--space-6) var(--space-7);
  margin-bottom: var(--space-5);
}

.hero-version {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.hero-version .value {
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--text-secondary);
}

.hero-version .value--next {
  color: var(--accent);
}

.hero-arrow {
  color: var(--text-muted);
  display: flex;
  flex: none;
}

.hero-note {
  font-size: var(--fs-sm);
  color: var(--text-muted);
}

.icon-list code {
  font-size: var(--fs-xs);
  background: var(--bg-card);
  padding: var(--space-1) var(--space-2);
  border-radius: var(--radius-sm);
}

.field-label-row {
  margin-bottom: var(--space-2);
}

.field-label-row .field-label {
  margin-bottom: 0;
}

.deploy-manual {
  margin-top: var(--space-5);
}

.deploy-manual-body {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  padding: var(--space-5);
}

.deploy-success-msg {
  color: var(--success);
  font-weight: 600;
  margin-bottom: var(--space-4);
}

.deploy-skipped-msg {
  color: var(--text-secondary);
  font-weight: 500;
}

.deploy-version-info {
  font-size: var(--fs-base);
  color: var(--text-muted);
  font-family: var(--mono);
}
</style>
