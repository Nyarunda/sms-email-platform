<script setup lang="ts">
import { cn } from '../../lib/utils'

const props = defineProps<{ class?: string }>()
</script>

<template>
  <div data-slot="card-footer" :class="cn('bg-muted/50 flex items-center rounded-b-xl border-t p-(--card-spacing)', props.class)"><slot /></div>
</template>
