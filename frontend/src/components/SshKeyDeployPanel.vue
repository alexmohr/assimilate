<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { ref, computed, watch } from 'vue'
import { deployAdminSshKey, deployAgentSshKey } from '../api/agents'
import type { DeploySshKeyResult } from '../api/agents'
import { extractError } from '../utils/error'
import ToggleSwitch from './ToggleSwitch.vue'
import type { KeyDeployMethod } from '../types/generated'

const props = withDefaults(
  defineProps<{
    sshHost: string
    sshUser?: string
    sshPort?: number
    showCredentials?: boolean
    /** The provider's key deploy method; omitted, SFTP is offered first as it always was. */
    keyDeploy?: KeyDeployMethod
    /**
     * Which of the server's keys to deploy: the repository key the agents borrow,
     * for a repository host, or the admin key the server logs in to agent hosts with.
     */
    serverKey?: 'repository' | 'admin'
  }>(),
  {
    sshUser: 'root',
    sshPort: 22,
    showCredentials: false,
    keyDeploy: 'sftp',
    serverKey: 'repository',
  },
)

const deployRequest = computed(() =>
  props.serverKey === 'admin' ? deployAdminSshKey : deployAgentSshKey,
)

const localHost = ref(props.sshHost)
const localUser = ref(props.sshUser)
const localPort = ref(props.sshPort)
const password = ref('')
const useSftp = ref(props.keyDeploy === 'sftp')

// The panel stays open while the provider above it changes, so the method
// the provider calls for has to follow, not only seed the first value.
watch(
  () => props.keyDeploy,
  (method) => {
    useSftp.value = method === 'sftp'
  },
)
const loading = ref(false)
const result = ref<DeploySshKeyResult | null>(null)

const effectiveHost = computed(() => (props.showCredentials ? localHost.value : props.sshHost))

const canDeploy = computed(() => !loading.value && !!password.value && !!effectiveHost.value.trim())

async function deploy(): Promise<void> {
  loading.value = true
  result.value = null
  try {
    result.value = await deployRequest.value({
      ssh_host: effectiveHost.value.trim(),
      ssh_user: (props.showCredentials ? localUser.value : props.sshUser).trim(),
      ssh_port: props.showCredentials ? localPort.value : props.sshPort,
      password: password.value,
      use_sftp: useSftp.value,
    })
  } catch (e: unknown) {
    result.value = { success: false, already_deployed: false, error: extractError(e) }
  } finally {
    loading.value = false
  }
}
</script>

<template>
  <div>
    <p
      v-if="serverKey === 'admin'"
      class="deploy-hint"
    >
      Deploy the server's admin SSH key to this agent host. The server logs in with it to deploy,
      start, stop and shut down the agent; agents never get it.
    </p>
    <p
      v-else
      class="deploy-hint"
    >
      Deploy the server's SSH public key to the target host for passwordless access.
    </p>
    <div class="deploy-fields">
      <template v-if="showCredentials">
        <div class="field">
          <label class="field-label">SSH host <span class="required">*</span></label>
          <input
            v-model="localHost"
            class="input mono"
            placeholder="e.g. 192.168.1.10"
          />
        </div>
        <div class="field-row">
          <div class="field">
            <label class="field-label">SSH user</label>
            <input
              v-model="localUser"
              class="input mono"
              placeholder="root"
            />
          </div>
          <div class="field field-narrow">
            <label class="field-label">SSH port</label>
            <input
              v-model.number="localPort"
              class="input"
              type="number"
              min="1"
              max="65535"
            />
          </div>
        </div>
      </template>
      <div class="field">
        <label class="field-label">SSH password <span class="required">*</span></label>
        <input
          v-model="password"
          class="input"
          type="password"
          placeholder="Password for initial login"
        />
      </div>
      <div class="field toggle-row">
        <span class="toggle-row-label">Use SFTP to deploy key (required for Hetzner)</span>
        <ToggleSwitch v-model="useSftp" />
      </div>
    </div>
    <div class="deploy-row">
      <button
        class="btn btn-sm btn-primary"
        :disabled="!canDeploy"
        @click="deploy"
      >
        {{ loading ? 'Deploying...' : 'Deploy Key' }}
      </button>
      <span
        v-if="result"
        class="deploy-result"
        :class="result.success || result.already_deployed ? 'result-ok' : 'result-error'"
      >
        <template v-if="result.already_deployed">Key already deployed</template>
        <template v-else-if="result.success">Key deployed successfully</template>
        <template v-else>{{ result.error ?? 'Deployment failed' }}</template>
      </span>
    </div>
  </div>
</template>

<style scoped>
.deploy-hint {
  font-size: var(--fs-sm);
  color: var(--text-muted);
  margin-bottom: var(--space-5);
}

.deploy-fields {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  margin-bottom: var(--space-5);
}

.deploy-fields .field {
  margin-bottom: 0;
}

.deploy-row {
  display: flex;
  align-items: center;
  gap: var(--space-5);
}

.result-error {
  color: var(--danger);
}
</style>
