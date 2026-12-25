<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

<script setup lang="ts">
/** Who an account is at the single sign-on provider, and since when. */
import { formatDate } from '../utils/format'
import type { SsoIdentity } from '../types/generated'

defineProps<{ identity: SsoIdentity }>()
</script>

<template>
  <dl class="info-grid">
    <dt>Provider</dt>
    <dd class="mono">{{ identity.issuer }}</dd>
    <dt>User ID there</dt>
    <dd class="mono">{{ identity.subject }}</dd>
    <dt>Linked</dt>
    <dd>{{ formatDate(identity.linked_at) }}</dd>
    <dt>Last sign-in</dt>
    <dd>{{ formatDate(identity.last_login_at, 'never') }}</dd>
  </dl>
</template>
