<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { createLocation, listLocations } from '../api/locations'
import { updateMachineLocation, type Machine } from '../api/machines'
import type { LocationRef } from '../types/generated'
import { extractError } from '../utils/error'
import EditableSection from './EditableSection.vue'
import HelpHint from './HelpHint.vue'
import PaneRow from './PaneRow.vue'

/**
 * Where a machine stands, chosen from the admin's list of locations. Two
 * machines in different locations make a copy offsite, which is what the
 * protection score asks.
 */
const props = defineProps<{
  machine: Machine
  canEdit: boolean
}>()

const emit = defineEmits<{ saved: [machine: Machine] }>()

/** A location's id, `null` for none, or a location still to be named. */
type Choice = number | 'new' | null

const editing = ref(false)
const saving = ref(false)
const error = ref<string | null>(null)
const locations = ref<LocationRef[]>([])
const choice = ref<Choice>(null)
const newName = ref('')

/** The locations the select offers, always including the current one. */
const options = computed<LocationRef[]>(() => {
  const current = props.machine.location
  if (current === null || locations.value.some((l) => l.id === current.id)) return locations.value
  return [current, ...locations.value]
})

/** The location that already has the name being typed, whatever its case. */
const sameName = computed<LocationRef | undefined>(() => {
  const name = newName.value.trim().toLowerCase()
  return options.value.find((l) => l.name.toLowerCase() === name)
})

const unnamed = computed(() => choice.value === 'new' && newName.value.trim() === '')

// The pane is reused when the page moves to another machine; a half-edited
// form belongs to the previous one.
watch(
  () => props.machine.id,
  () => {
    editing.value = false
  },
)

async function startEdit(): Promise<void> {
  choice.value = props.machine.location?.id ?? null
  newName.value = ''
  error.value = null
  editing.value = true
  try {
    locations.value = await listLocations()
  } catch (e: unknown) {
    error.value = extractError(e)
  }
}

/** The chosen location's id, after adding it to the list if it is new. */
async function chosenLocation(): Promise<number | null> {
  if (choice.value !== 'new') return choice.value
  if (sameName.value) return sameName.value.id
  const added = await createLocation(newName.value.trim())
  // Saving again after a failure finds it rather than adding it twice.
  locations.value = [...locations.value, added]
  return added.id
}

async function save(): Promise<void> {
  saving.value = true
  error.value = null
  try {
    const updated = await updateMachineLocation(props.machine.id, {
      location_id: await chosenLocation(),
    })
    editing.value = false
    emit('saved', updated)
  } catch (e: unknown) {
    error.value = extractError(e)
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <EditableSection
    label="Location"
    lede="Where this machine stands. A copy in another location counts as offsite."
    :editing="editing"
    :can-edit="canEdit"
    :saving="saving"
    :invalid="unnamed"
    :error="error"
    @edit="startEdit"
    @cancel="editing = false"
    @save="save"
  >
    <template #view>
      <dl class="info-grid">
        <dt>
          Location
          <HelpHint label="what the location is for">
            The protection score compares the location of a host with that of the repositories it
            backs up to. It cannot tell while either has none.
          </HelpHint>
        </dt>
        <dd>{{ machine.location?.name ?? 'Not set' }}</dd>
      </dl>
    </template>

    <template #edit>
      <div class="pane-rows">
        <PaneRow
          title="Location"
          label-for="machine-location"
          stack
        >
          <template #hint>
            The choices come from
            <RouterLink to="/locations">Settings, Locations</RouterLink>.
          </template>
          <select
            id="machine-location"
            v-model="choice"
            class="input"
          >
            <option :value="null">Not set</option>
            <option
              v-for="location in options"
              :key="location.id"
              :value="location.id"
            >
              {{ location.name }}
            </option>
            <option value="new">Add new location...</option>
          </select>
        </PaneRow>

        <div
          v-if="choice === 'new'"
          class="pane-nest"
        >
          <PaneRow
            title="Name of the new location"
            label-for="machine-location-name"
            :hint="
              sameName
                ? `${sameName.name} exists already and will be used.`
                : 'Added to the list for every machine to use.'
            "
            stack
          >
            <input
              id="machine-location-name"
              v-model="newName"
              class="input"
              type="text"
              maxlength="255"
            />
          </PaneRow>
        </div>
      </div>
    </template>
  </EditableSection>
</template>
