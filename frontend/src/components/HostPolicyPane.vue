<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed } from 'vue'
import {
  DESTRUCTIVE_POLICY_LABELS,
  POLICY_FILE,
  RESTORE_POLICY_LABELS,
  SELF_UPDATE_LABELS,
  UPDATE_POLICY_LABELS,
  destinationsLabel,
  hooksLabel,
  onOff,
  runsAsLabel,
  sourcesLabel,
  vmHelperLabel,
} from '../utils/hostPolicy'
import type { HostPolicyReport } from '../types/generated'

/**
 * What the agent's host lets the server make it do, read-only: the host sets
 * it in a root-owned file the server can neither write nor override, and the
 * agent reports it when it connects.
 */
const props = defineProps<{
  report: HostPolicyReport | null
}>()

const lede = computed<string>(() => {
  if (!props.report) return ''
  switch (props.report.source) {
    case 'file':
      return `Set on the host in ${POLICY_FILE}. The server can only read these; edit the file on the host and restart the agent. Upgrades never change it.`
    case 'default':
      return `This host has no policy file, so the defaults apply: the server may do everything agents always could. To narrow it, create ${POLICY_FILE} on the host and restart the agent.`
    case 'unsupported':
      return 'Windows has no policy file, so the defaults apply: the server may do everything agents always could.'
  }
})
</script>

<template>
  <section
    class="pane-section"
    data-testid="host-policy"
  >
    <p
      v-if="!report"
      class="muted"
    >
      This agent hasn't reported a host policy; agents from before host policies existed don't.
      Upgrading it makes it report one.
    </p>
    <template v-else>
      <p class="pane-lede host-policy-lede">{{ lede }}</p>
      <dl class="info-grid">
        <dt>Agent updates</dt>
        <dd>{{ UPDATE_POLICY_LABELS[report.policy.updates] }}</dd>
        <dt>Self-update</dt>
        <dd>{{ SELF_UPDATE_LABELS[report.self_update] }}</dd>
        <dt>Release key</dt>
        <dd class="mono">{{ report.release_key ?? 'None' }}</dd>
        <dt>Runs as</dt>
        <dd class="mono">{{ runsAsLabel(report) }}</dd>
        <dt>Hooks</dt>
        <dd>{{ hooksLabel(report.policy.hooks, report.hook_scripts) }}</dd>
        <dt>Restores</dt>
        <dd>{{ RESTORE_POLICY_LABELS[report.policy.restore] }}</dd>
        <dt>Database dumps</dt>
        <dd>{{ onOff(report.policy.database_dumps) }}</dd>
        <dt>Virtual machines</dt>
        <dd>{{ onOff(report.policy.vms) }}</dd>
        <template v-if="report.policy.vms">
          <dt>VM snapshots</dt>
          <dd>{{ vmHelperLabel(report.vm_helper) }}</dd>
          <dt>Allowed VMs</dt>
          <dd class="mono">{{ sourcesLabel(report.policy.vm_domains) }}</dd>
          <dt>VM staging folder</dt>
          <dd class="mono">{{ report.policy.vm_staging_dir ?? 'Any' }}</dd>
        </template>
        <dt>Deploy over SSH</dt>
        <dd>{{ onOff(report.policy.ssh_deploy) }}</dd>
        <dt>Backs up to</dt>
        <dd class="mono">{{ destinationsLabel(report.policy.destinations) }}</dd>
        <dt>Backs up folders</dt>
        <dd class="mono">{{ sourcesLabel(report.policy.sources) }}</dd>
        <dt>Deleting archives</dt>
        <dd>{{ DESTRUCTIVE_POLICY_LABELS[report.policy.destructive ?? 'allow'] }}</dd>
      </dl>
    </template>
  </section>
</template>

<style scoped>
.host-policy-lede {
  margin-bottom: var(--space-5);
}
</style>
