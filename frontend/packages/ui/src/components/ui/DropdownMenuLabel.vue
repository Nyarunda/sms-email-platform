<script setup lang="ts">
import { DropdownMenuLabel } from 'reka-ui'
import { cn } from '../../lib/utils'

const props = defineProps<{ class?: string }>()
</script>

<template>
  <DropdownMenuLabel :class="cn('px-2 py-1.5 text-sm font-medium', props.class)"><slot /></DropdownMenuLabel>
</template>
