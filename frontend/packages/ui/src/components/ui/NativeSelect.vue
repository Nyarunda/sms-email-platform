<script setup lang="ts">
import { ChevronDown } from 'lucide-vue-next'
import { cn } from '../../lib/utils'
import type { SelectOption } from '../../lib/types'

const props = defineProps<{ options: SelectOption[]; placeholder?: string; class?: string; id?: string }>()
const model = defineModel<string>()
</script>

<template>
  <div :class="cn('relative', props.class)">
    <select
      :id="props.id"
      v-model="model"
      class="border-input dark:bg-input/30 focus-visible:border-ring focus-visible:ring-ring/50 h-9 w-full appearance-none rounded-md border bg-transparent py-1 pr-8 pl-3 text-sm shadow-xs outline-none focus-visible:ring-[3px] disabled:opacity-50"
    >
      <option v-if="props.placeholder" value="">{{ props.placeholder }}</option>
      <option v-for="option in props.options" :key="option.value" :value="option.value">{{ option.label }}</option>
    </select>
    <ChevronDown class="text-muted-foreground pointer-events-none absolute top-1/2 right-2.5 size-4 -translate-y-1/2" aria-hidden="true" />
  </div>
</template>
