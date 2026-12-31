<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { MapPin, Plus } from '@lucide/vue'
import {
  createLocation,
  deleteLocation,
  listLocations,
  renameLocation,
  type Location,
} from '../api/locations'
import BaseModal from '../components/BaseModal.vue'
import BaseSpinner from '../components/BaseSpinner.vue'
import ConfirmDeleteDialog from '../components/ConfirmDeleteDialog.vue'
import DocsLink from '../components/DocsLink.vue'
import EmptyState from '../components/EmptyState.vue'
import ModalFormActions from '../components/ModalFormActions.vue'
import { useAsyncAction } from '../composables/useAsyncAction'

/** The admin's list of places, which every machine's Location select offers. */
const locations = ref<Location[]>([])
const { loading, error, run } = useAsyncAction('Failed to load locations')
loading.value = true

const showForm = ref(false)
/** The location being renamed, or `null` while adding one. */
const renaming = ref<Location | null>(null)
const name = ref('')
const { loading: saving, error: saveError, run: runSave } = useAsyncAction()

const deleteTarget = ref<Location | null>(null)
const { loading: deleting, error: deleteError, run: runDelete } = useAsyncAction()

async function fetchLocations(): Promise<void> {
  await run(async () => {
    locations.value = await listLocations()
  })
}

function openForm(location: Location | null): void {
  renaming.value = location
  name.value = location?.name ?? ''
  saveError.value = null
  showForm.value = true
}

async function submit(): Promise<void> {
  await runSave(async () => {
    if (renaming.value) await renameLocation(renaming.value.id, name.value.trim())
    else await createLocation(name.value.trim())
    showForm.value = false
    await fetchLocations()
  })
}

function openDelete(location: Location): void {
  deleteError.value = null
  deleteTarget.value = location
}

async function confirmDelete(target: Location): Promise<void> {
  await runDelete(async () => {
    await deleteLocation(target.id)
    deleteTarget.value = null
    await fetchLocations()
  })
}

onMounted(fetchLocations)
</script>

<template>
  <div>
    <div class="page-header">
      <h1 class="page-title">Locations</h1>
      <DocsLink topic="locations" />
      <div class="header-actions">
        <button
          class="btn btn-primary"
          type="button"
          @click="openForm(null)"
        >
          <Plus :size="14" />
          New
        </button>
      </div>
    </div>

    <p class="page-description">
      The places your machines stand in. This list fills the Location setting of every machine, and
      a copy in another location than its host counts as offsite.
    </p>

    <BaseSpinner
      v-if="loading"
      size="lg"
    />
    <div
      v-else-if="error"
      class="error-banner"
    >
      {{ error }}
    </div>
    <EmptyState
      v-else-if="locations.length === 0"
      :icon="MapPin"
      title="No locations yet"
      description="Add the first one, such as Office or Home, then choose it on your machines."
      action="New location"
      @action="openForm(null)"
    />
    <div
      v-else
      class="table-wrap table-wrap--framed"
    >
      <table class="data-table data-table--stack">
        <thead>
          <tr>
            <th>Name</th>
            <th>Machines</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="location in locations"
            :key="location.id"
          >
            <td class="name-cell">{{ location.name }}</td>
            <td data-label="Machines">{{ location.machines.join(', ') || 'None' }}</td>
            <td class="actions-cell">
              <button
                class="btn btn-sm btn-ghost"
                type="button"
                @click="openForm(location)"
              >
                Rename
              </button>
              <button
                class="btn btn-sm btn-ghost btn-danger-text"
                type="button"
                :disabled="location.machines.length > 0"
                :title="location.machines.length > 0 ? 'Machines are in this location' : undefined"
                @click="openDelete(location)"
              >
                Delete
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <BaseModal
      :open="showForm"
      :title="renaming ? 'Rename location' : 'New location'"
      docs="locations"
      form
      @close="showForm = false"
      @submit="submit"
    >
      <div class="field">
        <label
          class="field-label"
          for="location-name"
          >Name <span class="required">*</span></label
        >
        <input
          id="location-name"
          v-model="name"
          type="text"
          class="input"
          maxlength="255"
          required
        />
      </div>
      <template #footer>
        <ModalFormActions
          :submitting="saving"
          :disabled="!name.trim()"
          :error="saveError"
          submit-label="Save"
          submitting-label="Saving..."
          @cancel="showForm = false"
        />
      </template>
    </BaseModal>

    <ConfirmDeleteDialog
      v-if="deleteTarget"
      show
      title="Delete location"
      :submitting="deleting"
      :error="deleteError"
      @cancel="deleteTarget = null"
      @confirm="confirmDelete(deleteTarget)"
    >
      Delete <strong>{{ deleteTarget.name }}</strong>? No machine is in it.
    </ConfirmDeleteDialog>
  </div>
</template>
