<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { getSshCertificateAuthority, regenerateSshCertificateAuthority } from '../api/system'
import { useAsyncAction } from '../composables/useAsyncAction'
import { useClipboard } from '../composables/useClipboard'
import BaseModal from './BaseModal.vue'
import ReapplyRepoList from './ReapplyRepoList.vue'
import type { SshCertificateAuthorityResponse } from '../types/generated'

/**
 * The authority that signs the certificates agents get for a job: the line
 * its hosts trust, and a way to replace it. The server creates it when the
 * first append-only login switches to certificates.
 */
const authority = ref<SshCertificateAuthorityResponse | null>(null)
const line = computed<string | null>(() => authority.value?.authorized_keys_line ?? null)
const failedRepos = computed(() => authority.value?.failed_repos ?? [])

const confirming = ref(false)
const { error: loadError, run: runLoad } = useAsyncAction()
const { loading: replacing, error: replaceError, run: runReplace } = useAsyncAction()
const { copied, copy } = useClipboard()

onMounted(async () => {
  authority.value = (await runLoad(() => getSshCertificateAuthority())) ?? null
})

async function replace(): Promise<void> {
  const replaced = await runReplace(() => regenerateSshCertificateAuthority())
  if (replaced === undefined) return
  authority.value = replaced
  confirming.value = false
}
</script>

<template>
  <section
    class="ssh-ca"
    aria-labelledby="ssh-certificate-authority"
    data-testid="ssh-certificate-authority"
  >
    <div class="pane-head">
      <h3
        id="ssh-certificate-authority"
        class="section-title"
      >
        Certificate authority
      </h3>
      <button
        v-if="line !== null"
        class="btn btn-sm btn-ghost btn-danger-text"
        @click="confirming = true"
      >
        Regenerate
      </button>
    </div>
    <p class="pane-lede">
      Signs a certificate for each job on append-only logins that use
      <strong>Certificate for each job</strong>. Their hosts trust this line in place of the
      repository key. Agents never get the authority's key.
    </p>
    <p
      v-if="loadError"
      class="form-error"
    >
      {{ loadError }}
    </p>
    <div
      v-else-if="line !== null"
      class="token-box token-box--block"
    >
      <pre class="token-text token-text--plain">{{ line }}</pre>
      <button
        class="btn btn-sm btn-ghost"
        @click="copy(line)"
      >
        {{ copied ? 'Copied!' : 'Copy' }}
      </button>
    </div>
    <p
      v-else
      class="field-hint"
    >
      Created when the first login switches to certificates.
    </p>
    <ReapplyRepoList
      v-if="failedRepos.length > 0"
      :repos="failedRepos"
      data-testid="ssh-certificate-authority-failed"
    >
      the host does not trust the new authority yet, so backups fail. Open the repository and choose
      <strong>Reapply</strong> under Append-only.
    </ReapplyRepoList>

    <BaseModal
      :open="confirming"
      title="Regenerate certificate authority"
      @close="confirming = false"
    >
      <p>
        The server creates a new authority and has every host that takes certificates trust it in
        place of the old one. Certificates of the old one stop working there.
      </p>
      <p>A host that cannot be reached is listed afterwards, and its backups fail until Reapply.</p>
      <div
        v-if="replaceError"
        class="form-error"
      >
        {{ replaceError }}
      </div>
      <template #footer>
        <button
          class="btn btn-ghost"
          @click="confirming = false"
        >
          Cancel
        </button>
        <button
          class="btn btn-danger"
          :disabled="replacing"
          @click="replace"
        >
          {{ replacing ? 'Regenerating...' : 'Regenerate authority' }}
        </button>
      </template>
    </BaseModal>
  </section>
</template>

<style scoped>
.ssh-ca {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}
</style>
