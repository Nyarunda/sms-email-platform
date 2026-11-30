<script setup lang="ts">
import { TrendingDown, TrendingUp } from 'lucide-vue-next'
import type { Component } from 'vue'
import Badge from '../ui/Badge.vue'
import Card from '../ui/Card.vue'
import CardAction from '../ui/CardAction.vue'
import CardDescription from '../ui/CardDescription.vue'
import CardFooter from '../ui/CardFooter.vue'
import CardHeader from '../ui/CardHeader.vue'
import CardTitle from '../ui/CardTitle.vue'

/** A KPI card like the template's finance dashboard. */
const props = defineProps<{
  label: string
  value: string
  /** e.g. 12.5 (shows a green up badge) or -3 (red down badge). */
  trend?: number | null
  trendLabel?: string
  footer?: string
  hint?: string
  icon?: Component
}>()
</script>

<template>
  <Card class="from-primary/5 to-card dark:bg-card @container/card gap-4 bg-gradient-to-t">
    <CardHeader>
      <CardDescription class="flex items-center gap-2">
        <component :is="props.icon" v-if="props.icon" class="size-4" aria-hidden="true" />
        {{ props.label }}
      </CardDescription>
      <CardTitle class="text-2xl font-semibold tabular-nums @[250px]/card:text-3xl">{{ props.value }}</CardTitle>
      <CardAction v-if="props.trend !== undefined && props.trend !== null">
        <Badge :variant="props.trend >= 0 ? 'success' : 'destructive'">
          <TrendingUp v-if="props.trend >= 0" aria-hidden="true" />
          <TrendingDown v-else aria-hidden="true" />
          {{ props.trend >= 0 ? '+' : '' }}{{ props.trend.toFixed(1) }}%
          <span class="sr-only">{{ props.trendLabel }}</span>
        </Badge>
      </CardAction>
    </CardHeader>
    <CardFooter v-if="props.footer || props.hint || $slots.default" class="flex-col items-start gap-1 text-sm">
      <div v-if="props.footer" class="font-medium">{{ props.footer }}</div>
      <div v-if="props.hint" class="text-muted-foreground">{{ props.hint }}</div>
      <slot />
    </CardFooter>
  </Card>
</template>
