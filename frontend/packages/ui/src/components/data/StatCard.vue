<script setup lang="ts">
import { TrendingDown, TrendingUp } from 'lucide-vue-next'
import type { Component } from 'vue'
import Badge from '../ui/Badge.vue'
import Card from '../ui/Card.vue'
import CardContent from '../ui/CardContent.vue'
import CardDescription from '../ui/CardDescription.vue'
import CardHeader from '../ui/CardHeader.vue'
import CardTitle from '../ui/CardTitle.vue'

/** A metric card like the template's default dashboard: icon tile, label, big number, trend badge, hint. */
const props = defineProps<{
  label: string
  value: string
  icon?: Component
  /** e.g. 12.5 (up) or -3 (down) percent. */
  trend?: number | null
  trendLabel?: string
  hint?: string
  footer?: string
}>()
</script>

<template>
  <Card class="from-primary/5 to-card dark:bg-card bg-linear-to-t shadow-xs">
    <CardHeader>
      <CardTitle v-if="props.icon">
        <div class="bg-muted text-muted-foreground flex size-7 items-center justify-center rounded-lg border">
          <component :is="props.icon" class="size-4" aria-hidden="true" />
        </div>
      </CardTitle>
      <CardDescription>{{ props.label }}</CardDescription>
    </CardHeader>
    <CardContent class="flex flex-col gap-1">
      <div class="flex flex-wrap items-center gap-2">
        <div class="text-3xl leading-none font-medium tracking-tight tabular-nums">{{ props.value }}</div>
        <Badge v-if="props.trend !== undefined && props.trend !== null" :variant="props.trend >= 0 ? 'default' : 'destructive'">
          <TrendingUp v-if="props.trend >= 0" class="size-3" aria-hidden="true" />
          <TrendingDown v-else class="size-3" aria-hidden="true" />
          {{ props.trend >= 0 ? '+' : '' }}{{ props.trend.toFixed(1) }}%
          <span v-if="props.trendLabel" class="sr-only">{{ props.trendLabel }}</span>
        </Badge>
      </div>
      <p v-if="props.footer" class="text-muted-foreground text-sm">{{ props.footer }}</p>
      <p v-if="props.hint" class="text-muted-foreground text-xs">{{ props.hint }}</p>
      <slot />
    </CardContent>
  </Card>
</template>
