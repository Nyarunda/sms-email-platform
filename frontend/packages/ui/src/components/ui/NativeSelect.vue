<script setup lang="ts">
import { ChevronDown } from 'lucide-vue-next'
import { cn } from '../../lib/utils'
import type { SelectOption } from '../../lib/types'

const props = withDefaults(
  defineProps<{ options: SelectOption[]; placeholder?: string; class?: string; id?: string; size?: 'default' | 'sm' }>(),
  { size: 'default' },
)
const model = defineModel<string>()
</script>

<template>
  <div :class="cn('relative', props.class)">
    <select
      :id="props.id"
      v-model="model"
      data-slot="select"
      :class="cn('border-input placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-ring/50 disabled:bg-input/50 aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:bg-input/30 dark:disabled:bg-input/80 dark:aria-invalid:border-destructive/50 dark:aria-invalid:ring-destructive/40 w-full min-w-0 rounded-lg border bg-transparent text-base transition-colors outline-none focus-visible:ring-3 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:ring-3 md:text-sm appearance-none pr-8 pl-2.5', props.size === 'sm' ? 'h-7 rounded-[min(var(--radius-md),12px)] text-[0.8rem] md:text-[0.8rem]' : 'h-8')"
    >
      <option v-if="props.placeholder" value="">{{ props.placeholder }}</option>
      <option v-for="option in props.options" :key="option.value" :value="option.value">{{ option.label }}</option>
    </select>
    <ChevronDown class="text-muted-foreground pointer-events-none absolute top-1/2 right-2.5 size-4 -translate-y-1/2" aria-hidden="true" />
  </div>
</template>
