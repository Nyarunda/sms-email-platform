<script setup lang="ts">
import { computed, ref } from 'vue'
import type { ChartSeries } from '../../lib/types'

/**
 * A small dependency-free area chart (SVG). `data` is one object per x
 * value, e.g. { day: '2026-11-01', sent: 120, delivered: 110 }.
 */
const props = withDefaults(
  defineProps<{
    data: Record<string, string | number>[]
    xKey: string
    series: ChartSeries[]
    height?: number
    formatX?: (value: string) => string
    formatY?: (value: number) => string
  }>(),
  { height: 240 },
)

const width = 800
const pad = { top: 12, right: 12, bottom: 28, left: 44 }
const hover = ref<number | null>(null)

const max = computed(() => {
  let m = 0
  for (const row of props.data) for (const s of props.series) m = Math.max(m, Number(row[s.key]) || 0)
  // A rounded top so the axis labels are tidy.
  if (m <= 0) return 10
  const magnitude = 10 ** Math.floor(Math.log10(m))
  return Math.ceil(m / magnitude) * magnitude
})

const x = (i: number) =>
  pad.left + (props.data.length <= 1 ? 0 : (i / (props.data.length - 1)) * (width - pad.left - pad.right))
const y = (v: number) => pad.top + (1 - v / max.value) * (props.height - pad.top - pad.bottom)

const paths = computed(() =>
  props.series.map((s) => {
    const points = props.data.map((row, i) => `${x(i).toFixed(1)},${y(Number(row[s.key]) || 0).toFixed(1)}`)
    const line = points.length ? `M${points.join('L')}` : ''
    const area = points.length
      ? `${line}L${x(props.data.length - 1).toFixed(1)},${y(0)}L${x(0).toFixed(1)},${y(0)}Z`
      : ''
    return { ...s, line, area }
  }),
)

const ticks = computed(() => [0, 0.25, 0.5, 0.75, 1].map((f) => Math.round(max.value * f)))
const labelEvery = computed(() => Math.max(1, Math.ceil(props.data.length / 7)))
const fmtX = (v: string) => (props.formatX ? props.formatX(v) : v)
const fmtY = (v: number) => (props.formatY ? props.formatY(v) : v.toLocaleString())

function onMove(event: MouseEvent) {
  const svg = event.currentTarget as SVGSVGElement
  const box = svg.getBoundingClientRect()
  const px = ((event.clientX - box.left) / box.width) * width
  const span = (width - pad.left - pad.right) / Math.max(1, props.data.length - 1)
  const i = Math.round((px - pad.left) / span)
  hover.value = i >= 0 && i < props.data.length ? i : null
}

const summary = computed(
  () =>
    `Chart of ${props.series.map((s) => s.label).join(' and ')} over ${props.data.length} points.`,
)
</script>

<template>
  <figure class="relative w-full">
    <svg
      :viewBox="`0 0 ${width} ${props.height}`"
      class="h-auto w-full overflow-visible"
      role="img"
      :aria-label="summary"
      preserveAspectRatio="none"
      @mousemove="onMove"
      @mouseleave="hover = null"
    >
      <defs>
        <linearGradient v-for="s in paths" :id="`fill-${s.key}`" :key="s.key" x1="0" x2="0" y1="0" y2="1">
          <stop offset="5%" :stop-color="s.color" stop-opacity="0.35" />
          <stop offset="95%" :stop-color="s.color" stop-opacity="0.02" />
        </linearGradient>
      </defs>
      <g class="text-muted-foreground" font-size="11" fill="currentColor">
        <g v-for="t in ticks" :key="t">
          <line :x1="pad.left" :x2="width - pad.right" :y1="y(t)" :y2="y(t)" stroke="currentColor" stroke-opacity="0.15" />
          <text :x="pad.left - 8" :y="y(t) + 4" text-anchor="end">{{ fmtY(t) }}</text>
        </g>
        <template v-for="(row, i) in props.data" :key="`x-${i}`">
          <text v-if="i % labelEvery === 0" :x="x(i)" :y="props.height - 8" text-anchor="middle">{{ fmtX(String(row[props.xKey])) }}</text>
        </template>
      </g>
      <g v-for="s in paths" :key="s.key">
        <path :d="s.area" :fill="`url(#fill-${s.key})`" />
        <path :d="s.line" fill="none" :stroke="s.color" stroke-width="2" vector-effect="non-scaling-stroke" />
      </g>
      <line
        v-if="hover !== null"
        :x1="x(hover)"
        :x2="x(hover)"
        :y1="pad.top"
        :y2="props.height - pad.bottom"
        stroke="currentColor"
        stroke-opacity="0.3"
      />
    </svg>
    <div
      v-if="hover !== null && props.data[hover]"
      class="bg-popover text-popover-foreground pointer-events-none absolute top-2 rounded-md border px-3 py-2 text-xs shadow-md"
      :style="{ left: `${Math.min(80, (x(hover) / width) * 100)}%` }"
    >
      <div class="mb-1 font-medium">{{ fmtX(String(props.data[hover]![props.xKey])) }}</div>
      <div v-for="s in props.series" :key="s.key" class="flex items-center gap-2">
        <span class="size-2 rounded-sm" :style="{ background: s.color }" aria-hidden="true" />
        <span class="text-muted-foreground">{{ s.label }}</span>
        <span class="ml-auto font-medium tabular-nums">{{ fmtY(Number(props.data[hover]![s.key]) || 0) }}</span>
      </div>
    </div>
    <figcaption class="mt-2 flex flex-wrap gap-4 text-xs">
      <span v-for="s in props.series" :key="s.key" class="flex items-center gap-1.5">
        <span class="size-2.5 rounded-sm" :style="{ background: s.color }" aria-hidden="true" />{{ s.label }}
      </span>
    </figcaption>
  </figure>
</template>
