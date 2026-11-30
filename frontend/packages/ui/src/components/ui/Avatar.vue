<script setup lang="ts">
import { computed } from 'vue'
import { cn } from '../../lib/utils'

const props = defineProps<{ name: string; class?: string }>()
const initials = computed(() =>
  props.name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? '')
    .join(''),
)
</script>

<template>
  <span
    :class="cn('bg-muted text-foreground flex size-8 shrink-0 items-center justify-center rounded-lg text-xs font-medium', props.class)"
    aria-hidden="true"
  >
    {{ initials || '?' }}
  </span>
</template>
