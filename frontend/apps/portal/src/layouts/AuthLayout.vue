<script setup lang="ts">
import { Card, CardContent, CardDescription, CardHeader, CardTitle, ThemeToggle } from '@stemic/ui'

const props = defineProps<{ title: string; description?: string }>()
</script>

<template>
  <div class="bg-muted/40 relative flex min-h-svh flex-col items-center justify-center gap-6 p-6">
    <div class="absolute top-4 right-4"><ThemeToggle /></div>
    <div class="flex items-center gap-2 font-semibold">
      <span class="bg-primary text-primary-foreground flex size-8 items-center justify-center rounded-lg">S</span>
      Stemic
    </div>
    <Card class="w-full max-w-sm">
      <CardHeader class="text-center">
        <CardTitle class="text-xl">{{ props.title }}</CardTitle>
        <CardDescription v-if="props.description">{{ props.description }}</CardDescription>
      </CardHeader>
      <CardContent><slot /></CardContent>
    </Card>
    <div v-if="$slots.footer" class="text-muted-foreground text-center text-sm"><slot name="footer" /></div>
  </div>
</template>
