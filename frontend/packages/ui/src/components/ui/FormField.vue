<script setup lang="ts">
import Label from './Label.vue'

/** A label, the control (default slot), and a hint or error under it. */
const props = defineProps<{ label: string; for?: string; hint?: string; error?: string | null; required?: boolean }>()
</script>

<template>
  <div class="grid gap-1.5">
    <Label :for="props.for">
      {{ props.label }}<span v-if="props.required" class="text-destructive" aria-hidden="true">*</span>
    </Label>
    <slot />
    <p v-if="props.error" class="text-destructive text-sm" role="alert">{{ props.error }}</p>
    <p v-else-if="props.hint" class="text-muted-foreground text-xs">{{ props.hint }}</p>
  </div>
</template>
