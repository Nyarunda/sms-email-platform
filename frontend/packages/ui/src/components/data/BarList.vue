<script setup lang="ts">
import { computed } from 'vue'

/** Labelled horizontal bars, e.g. spend by channel. */
const props = defineProps<{ items: { label: string; value: number; display?: string; color?: string }[] }>()
const max = computed(() => Math.max(1, ...props.items.map((i) => i.value)))
</script>

<template>
  <ul class="grid gap-3">
    <li v-for="item in props.items" :key="item.label" class="grid gap-1.5">
      <div class="flex items-center justify-between text-sm">
        <span>{{ item.label }}</span>
        <span class="font-medium tabular-nums">{{ item.display ?? item.value.toLocaleString() }}</span>
      </div>
      <div class="bg-muted h-2 overflow-hidden rounded-full">
        <div
          class="h-full rounded-full"
          :style="{ width: `${(item.value / max) * 100}%`, background: item.color ?? 'var(--chart-1)' }"
        />
      </div>
    </li>
  </ul>
</template>
