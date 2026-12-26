<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref } from 'vue'
import { previewSummaryReport, sendSummaryReport, updateSummaryReport } from '../api/notifications'
import { useTimezone } from '../composables/useTimezone'
import { useToast } from '../composables/useToast'
import { extractError } from '../utils/error'
import { REPORT_FREQUENCIES, REPORT_WEEKDAYS, reportScheduleLabel } from '../utils/summaryReport'
import type {
  NotificationChannelResponse,
  SummaryReportPreview,
  SummaryReportSettings,
} from '../types/generated'
import BaseModal from './BaseModal.vue'
import EditableSection from './EditableSection.vue'
import PaneRow from './PaneRow.vue'

/**
 * When a channel sends its summary report, with a preview of the current one
 * and a way to send it right away. Both use the saved settings.
 */
const props = defineProps<{ channel: NotificationChannelResponse }>()
const emit = defineEmits<{ updated: [channel: NotificationChannelResponse] }>()

const toast = useToast()
const { timezone } = useTimezone()
const zoneLabel = computed((): string =>
  timezone.value ? `the server's timezone (${timezone.value})` : "the server's timezone",
)

const editing = ref(false)
const saving = ref(false)
const error = ref<string | null>(null)
const draft = ref<SummaryReportSettings>({ ...props.channel.report })

function startEdit(): void {
  draft.value = { ...props.channel.report }
  error.value = null
  editing.value = true
}

async function save(): Promise<void> {
  // An emptied time field reads as an empty string.
  if (!draft.value.time) {
    error.value = 'Needs a time of day.'
    return
  }
  saving.value = true
  error.value = null
  try {
    emit('updated', await updateSummaryReport(props.channel.id, draft.value))
    editing.value = false
    toast.success('Summary report saved')
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    saving.value = false
  }
}

const preview = ref<SummaryReportPreview | null>(null)
const previewing = ref(false)

async function showPreview(): Promise<void> {
  previewing.value = true
  try {
    preview.value = await previewSummaryReport(props.channel.id)
  } catch (e: unknown) {
    toast.error(`Could not preview the report: ${extractError(e)}`)
  } finally {
    previewing.value = false
  }
}

const sending = ref(false)

async function sendNow(): Promise<void> {
  const { id, name } = props.channel
  sending.value = true
  try {
    await sendSummaryReport(id)
    toast.success(`Summary report sent to ${name}`)
  } catch (e: unknown) {
    toast.error(`Summary report to ${name} failed: ${extractError(e)}`)
  } finally {
    sending.value = false
  }
}
</script>

<template>
  <div class="pane-section">
    <EditableSection
      lede="One message about the last day or week: backups, overdue schedules, quotas, storage, agents and checks. It only covers what the channel's scope allows."
      :editing="editing"
      can-edit
      :saving="saving"
      :error="error"
      @edit="startEdit"
      @cancel="editing = false"
      @save="save"
    >
      <template #view>
        <dl class="info-grid">
          <dt>Sent</dt>
          <dd :class="{ muted: channel.report.frequency === 'off' }">
            {{ reportScheduleLabel(channel.report) }}
          </dd>
        </dl>
      </template>
      <template #edit>
        <div class="pane-rows">
          <PaneRow
            title="Frequency"
            label-for="report-frequency"
          >
            <select
              id="report-frequency"
              v-model="draft.frequency"
              class="input select-input"
            >
              <option
                v-for="option in REPORT_FREQUENCIES"
                :key="option.value"
                :value="option.value"
              >
                {{ option.label }}
              </option>
            </select>
          </PaneRow>
          <PaneRow
            v-if="draft.frequency === 'weekly'"
            title="Day"
            label-for="report-weekday"
          >
            <select
              id="report-weekday"
              v-model="draft.weekday"
              class="input select-input"
            >
              <option
                v-for="option in REPORT_WEEKDAYS"
                :key="option.value"
                :value="option.value"
              >
                {{ option.label }}
              </option>
            </select>
          </PaneRow>
          <PaneRow
            v-if="draft.frequency !== 'off'"
            title="Time"
            label-for="report-time"
            :hint="`In ${zoneLabel}.`"
          >
            <input
              id="report-time"
              v-model="draft.time"
              class="input"
              type="time"
            />
          </PaneRow>
        </div>
      </template>
    </EditableSection>
    <div
      v-if="!editing"
      class="report-actions"
    >
      <button
        class="btn btn-sm btn-ghost"
        type="button"
        :disabled="previewing"
        @click="showPreview"
      >
        {{ previewing ? 'Loading...' : 'Preview' }}
      </button>
      <button
        class="btn btn-sm btn-ghost"
        type="button"
        :disabled="sending"
        @click="sendNow"
      >
        {{ sending ? 'Sending...' : 'Send now' }}
      </button>
    </div>

    <BaseModal
      :open="preview !== null"
      title="Summary report preview"
      size="lg"
      @close="preview = null"
    >
      <template v-if="preview">
        <dl class="info-grid">
          <dt>{{ preview.html === null ? 'Title' : 'Subject' }}</dt>
          <dd>{{ preview.subject }}</dd>
        </dl>
        <!-- Sandboxed: nothing in the email may run or navigate. -->
        <iframe
          v-if="preview.html !== null"
          class="report-html"
          title="Email preview"
          sandbox=""
          :srcdoc="preview.html"
        />
        <pre
          v-else
          class="report-text"
          >{{ preview.text }}</pre>
      </template>
    </BaseModal>
  </div>
</template>

<style scoped>
.report-actions {
  display: flex;
  gap: var(--space-2);
  margin-top: var(--space-4);
}

.report-html {
  width: 100%;
  height: 60vh;
  margin-top: var(--space-4);
  border: 1px solid var(--border);
  border-radius: var(--radius);
}

.report-text {
  margin-top: var(--space-4);
  font-size: var(--fs-sm);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
