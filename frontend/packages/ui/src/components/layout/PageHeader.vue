<script setup lang="ts">
/** A page's title row, as in the template: large light title, muted description, small actions on the right. */
const props = defineProps<{ title: string; description?: string }>()
</script>

<template>
  <div class="mb-4 flex flex-col items-start gap-4 sm:flex-row sm:items-end sm:justify-between">
    <div class="flex flex-col gap-1">
      <h1 class="text-3xl tracking-tight">{{ props.title }}</h1>
      <p v-if="props.description" class="text-muted-foreground text-sm">{{ props.description }}</p>
    </div>
    <div v-if="$slots.actions" class="flex flex-wrap items-center gap-2"><slot name="actions" /></div>
  </div>
</template>
