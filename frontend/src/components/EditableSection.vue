<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * A settings pane that flips between a read-only view and an inline edit form.
 *
 * The read/edit/error/Cancel-Save shell was repeated verbatim for every
 * editable settings card; only the two bodies ever differed.
 *
 * It draws no heading and no panel of its own: the settings rail beside it has
 * already named the section, and a bordered card repeating that name one line
 * below the rail is what this shape used to do. The Edit button sits in the
 * pane head rather than in a footer under the body, so it stays put as the
 * body grows.
 */
defineProps<{
  /**
   * The group's label, for a section that is one of several in its pane. It
   * shares a row with the Edit button, the way a `.pane-section-head` does,
   * rather than sitting on a line of its own above it.
   */
  label?: string
  /** The sentence that says what the section is for, shown under the head. */
  lede?: string
  /** Whether the edit form is showing. Owned by the parent. */
  editing: boolean
  /** Hides the Edit button entirely, e.g. for read-only imported hosts. */
  canEdit?: boolean
  saving?: boolean
  /** Something typed cannot be saved; its own field says why. */
  invalid?: boolean
  error?: string | null
  /** What saving would do, beside the buttons, e.g. "2 parts changed, not saved". */
  status?: string
  /** Keeps Cancel and Save in sight while a long form scrolls. */
  stickyActions?: boolean
}>()

const emit = defineEmits<{
  edit: []
  cancel: []
  save: []
}>()
</script>

<template>
  <section class="edit-block">
    <!-- With no lede and no label the Edit button is the row's only child, and
         a lone child of a space-between row sits at the leading edge. -->
    <div
      v-if="label"
      class="pane-section-head"
    >
      <p class="group-label group-label--lg">{{ label }}</p>
      <button
        v-if="canEdit && !editing"
        class="btn btn-sm btn-ghost"
        type="button"
        @click="emit('edit')"
      >
        Edit
      </button>
    </div>
    <div
      v-else-if="lede || (canEdit && !editing)"
      class="pane-head"
      :class="{ 'pane-head--end': !lede }"
    >
      <!-- Said in words, not behind a lone "?": that icon on a row of its own
           was the first thing every opened settings section showed. -->
      <p
        v-if="lede"
        class="pane-lede"
      >
        {{ lede }}
      </p>
      <button
        v-if="canEdit && !editing"
        class="btn btn-sm btn-ghost"
        type="button"
        @click="emit('edit')"
      >
        Edit
      </button>
    </div>
    <!-- Under a label too, the lede is said in words, not behind a lone "?". -->
    <p
      v-if="label && lede"
      class="pane-lede"
    >
      {{ lede }}
    </p>
    <template v-if="!editing">
      <slot name="view" />
      <!-- A footnote in words, not a "?" alone on the last line. -->
      <p
        v-if="$slots.hint"
        class="field-hint"
      >
        <slot name="hint" />
      </p>
    </template>
    <template v-else>
      <slot name="edit" />
      <div
        v-if="error"
        class="form-error"
      >
        {{ error }}
      </div>
      <div
        class="edit-footer"
        :class="{ 'edit-footer--sticky flush-rows': stickyActions }"
      >
        <div
          class="info-actions"
          :class="{ 'flush-row': stickyActions }"
        >
          <span
            class="edit-status"
            role="status"
            >{{ status }}</span
          >
          <button
            class="btn btn-sm btn-ghost"
            type="button"
            :disabled="saving"
            @click="emit('cancel')"
          >
            Cancel
          </button>
          <button
            class="btn btn-sm btn-primary"
            type="button"
            :disabled="saving || invalid"
            @click="emit('save')"
          >
            {{ saving ? 'Saving...' : 'Save' }}
          </button>
        </div>
      </div>
    </template>
  </section>
</template>

<style scoped>
.edit-status {
  flex: 1;
  color: var(--text-secondary);
  font-size: var(--fs-sm);
}

.edit-footer--sticky {
  position: sticky;
  bottom: 0;
  /* Against the last row: that and the bar share one line. */
  margin-top: calc(-1 * var(--space-6));
  /* Over a dragged or focused row of the form it covers. */
  z-index: 1;
  background: var(--bg-card);
}

.edit-footer--sticky > .info-actions {
  margin-top: 0;
  padding-block: var(--space-5);
}
</style>
