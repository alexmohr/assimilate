<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/**
 * A `?` that opens the documentation for the page, dialog or field it sits
 * beside, in a new tab so a half-filled form is not lost. `HelpHint` is the
 * other `?`: it explains one setting in place and leads nowhere.
 */
import { computed } from 'vue'
import { CircleQuestionMark } from '@lucide/vue'
import { DOCS_TARGETS, docsUrl, type DocsTopic } from '../utils/docs'

const props = defineProps<{ topic: DocsTopic }>()

const href = computed(() => docsUrl(props.topic))
const title = computed(() => `Documentation: ${DOCS_TARGETS[props.topic].heading}`)
</script>

<template>
  <a
    :href="href"
    :title="title"
    target="_blank"
    rel="noopener"
    class="docs-link"
    aria-label="Documentation"
  >
    <CircleQuestionMark :size="16" />
  </a>
</template>
