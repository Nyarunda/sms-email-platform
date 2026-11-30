<script setup lang="ts">
import { cn } from '../../lib/utils'

const props = withDefaults(defineProps<{ class?: string; size?: 'default' | 'sm' }>(), { size: 'default' })
</script>

<template>
  <div
    data-slot="card"
    :data-size="props.size"
    :class="
      cn(
        'group/card bg-card text-card-foreground ring-foreground/10 flex flex-col gap-(--card-spacing) overflow-hidden rounded-xl py-(--card-spacing) text-sm ring-1 [--card-spacing:--spacing(4)] has-data-[slot=card-footer]:pb-0 data-[size=sm]:[--card-spacing:--spacing(3)] data-[size=sm]:has-data-[slot=card-footer]:pb-0',
        props.class,
      )
    "
  >
    <slot />
  </div>
</template>
