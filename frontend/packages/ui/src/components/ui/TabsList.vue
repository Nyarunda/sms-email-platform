<script setup lang="ts">
import { TabsList } from 'reka-ui'
import { cn } from '../../lib/utils'

const props = defineProps<{ class?: string }>()
</script>

<template>
  <TabsList :class="cn('bg-muted text-muted-foreground inline-flex h-8 w-fit items-center justify-center rounded-lg p-[3px]', props.class)">
    <slot />
  </TabsList>
</template>
