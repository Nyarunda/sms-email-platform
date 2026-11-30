<script setup lang="ts">
const props = defineProps<{ id?: string }>()
const model = defineModel<boolean>()
</script>

<template>
  <input
    :id="props.id"
    v-model="model"
    type="checkbox"
    class="border-input accent-primary focus-visible:ring-ring/50 size-4 shrink-0 rounded-[4px] border shadow-xs outline-none focus-visible:ring-[3px]"
  />
</template>
