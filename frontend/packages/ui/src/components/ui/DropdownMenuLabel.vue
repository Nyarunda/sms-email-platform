<script setup lang="ts">
import { DropdownMenuLabel } from 'reka-ui'
import { cn } from '../../lib/utils'

const props = defineProps<{ class?: string }>()
</script>

<template>
  <DropdownMenuLabel :class="cn('text-muted-foreground px-1.5 py-1 text-xs font-medium', props.class)"><slot /></DropdownMenuLabel>
</template>
