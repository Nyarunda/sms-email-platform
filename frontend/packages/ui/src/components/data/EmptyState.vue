<script setup lang="ts">
import { Inbox } from 'lucide-vue-next'
import type { Component } from 'vue'

const props = defineProps<{ title: string; description?: string; icon?: Component }>()
</script>

<template>
  <div class="flex flex-col items-center justify-center gap-2 px-4 py-12 text-center">
    <div class="bg-muted text-muted-foreground mb-1 flex size-10 items-center justify-center rounded-full">
      <component :is="props.icon ?? Inbox" class="size-5" aria-hidden="true" />
    </div>
    <p class="font-medium">{{ props.title }}</p>
    <p v-if="props.description" class="text-muted-foreground max-w-sm text-sm">{{ props.description }}</p>
    <div v-if="$slots.default" class="mt-2"><slot /></div>
  </div>
</template>
