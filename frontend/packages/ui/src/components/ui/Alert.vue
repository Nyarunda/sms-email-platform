<script setup lang="ts">
import { cn } from '../../lib/utils'

const props = withDefaults(defineProps<{ variant?: 'default' | 'destructive' | 'warning' | 'success'; class?: string }>(), {
  variant: 'default',
})
</script>

<template>
  <div
    role="alert"
    :class="
      cn(
        'relative w-full rounded-lg border px-4 py-3 text-sm grid grid-cols-1 has-[>svg]:grid-cols-[calc(var(--spacing)*4)_1fr] has-[>svg]:gap-x-3 gap-y-0.5 items-start [&>svg]:size-4 [&>svg]:translate-y-0.5',
        props.variant === 'destructive' && 'text-destructive bg-card [&>svg]:text-current',
        props.variant === 'warning' && 'text-warning bg-card border-warning/40',
        props.variant === 'success' && 'text-success bg-card border-success/40',
        props.variant === 'default' && 'bg-card text-card-foreground',
        props.class,
      )
    "
  >
    <slot />
  </div>
</template>
