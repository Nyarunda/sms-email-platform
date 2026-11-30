<script setup lang="ts">
import { AuthLayout } from '@stemic/ui'

const props = withDefaults(defineProps<{ title: string; description?: string; panelTitle?: string; panelText?: string }>(), {
  panelTitle: 'Stemic',
  panelText: 'SMS, email and WhatsApp for your business',
})
</script>

<template>
  <AuthLayout :title="props.title" :description="props.description" :panel-title="props.panelTitle" :panel-text="props.panelText">
    <slot />
    <template v-if="$slots.footer" #footer><slot name="footer" /></template>
  </AuthLayout>
</template>
