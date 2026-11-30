<script setup lang="ts">
import { useElementSize } from '@vueuse/core'
import { computed, ref } from 'vue'
import type { ChartSeries } from '../../lib/types'

/**
 * The template's activity chart without a chart library: smooth curves, the
 * first series as a shaded area and the rest as lines, horizontal grid lines
 * only, no y-axis, legend top-right, and a tooltip on hover.
 * `data` is one object per x value, e.g. { day: '2026-11-01', sent: 120 }.
 */
const props = withDefaults(
  defineProps<{
    data: Record<string, string | number>[]
    xKey: string
    series: ChartSeries[]
    /** Which series are shaded areas (default: the first). */
    areas?: string[]
    height?: number
    formatX?: (value: string) => string
    formatTooltipX?: (value: string) => string
    formatY?: (value: number) => string
  }>(),
  { height: 320 },
)

const box = ref<HTMLElement | null>(null)
const { width } = useElementSize(box)
const pad = { top: 8, right: 8, bottom: 24, left: 8 }
const hover = ref<number | null>(null)
const areaKeys = computed(() => props.areas ?? (props.series[0] ? [props.series[0].key] : []))
const plotHeight = computed(() => props.height - pad.top - pad.bottom)

const max = computed(() => {
  let m = 0
  for (const row of props.data) for (const s of props.series) m = Math.max(m, Number(row[s.key]) || 0)
  return m > 0 ? m * 1.1 : 10
})
const x = (i: number) => {
  const w = Math.max(0, width.value - pad.left - pad.right)
  return pad.left + (props.data.length <= 1 ? w / 2 : (i / (props.data.length - 1)) * w)
}
const y = (v: number) => pad.top + (1 - v / max.value) * plotHeight.value

/** Monotone cubic curve (no overshoot below zero), like recharts' "natural" look. */
function smooth(points: [number, number][]): string {
  if (points.length === 0) return ''
  if (points.length === 1) return `M${points[0]![0]},${points[0]![1]}`
  const n = points.length
  const dx: number[] = []
  const slope: number[] = []
  for (let i = 0; i < n - 1; i++) {
    dx[i] = points[i + 1]![0] - points[i]![0]
    slope[i] = (points[i + 1]![1] - points[i]![1]) / (dx[i] || 1)
  }
  const m: number[] = [slope[0]!]
  for (let i = 1; i < n - 1; i++) m[i] = slope[i - 1]! * slope[i]! <= 0 ? 0 : (slope[i - 1]! + slope[i]!) / 2
  m[n - 1] = slope[n - 2]!
  let d = `M${points[0]![0].toFixed(1)},${points[0]![1].toFixed(1)}`
  for (let i = 0; i < n - 1; i++) {
    const [x0, y0] = points[i]!
    const [x1, y1] = points[i + 1]!
    const h = dx[i]! / 3
    d += `C${(x0 + h).toFixed(1)},${(y0 + m[i]! * h).toFixed(1)} ${(x1 - h).toFixed(1)},${(y1 - m[i + 1]! * h).toFixed(1)} ${x1.toFixed(1)},${y1.toFixed(1)}`
  }
  return d
}

const paths = computed(() =>
  props.series.map((s) => {
    const points = props.data.map((row, i) => [x(i), y(Number(row[s.key]) || 0)] as [number, number])
    const line = smooth(points)
    const isArea = areaKeys.value.includes(s.key)
    const area =
      isArea && points.length > 1
        ? `${line}L${points[points.length - 1]![0].toFixed(1)},${y(0)}L${points[0]![0].toFixed(1)},${y(0)}Z`
        : ''
    return { ...s, line, area, isArea }
  }),
)

const grid = computed(() => [0, 0.25, 0.5, 0.75, 1].map((f) => pad.top + f * plotHeight.value))
// Leave at least ~48px between x labels (minTickGap).
const labelEvery = computed(() => Math.max(1, Math.ceil(props.data.length / Math.max(1, Math.floor(width.value / 72)))))
const fmtX = (v: string) => (props.formatX ? props.formatX(v) : v)
const fmtTipX = (v: string) => (props.formatTooltipX ? props.formatTooltipX(v) : fmtX(v))
const fmtY = (v: number) => (props.formatY ? props.formatY(v) : v.toLocaleString())

function onMove(event: MouseEvent) {
  if (!box.value || props.data.length === 0) return
  const rect = box.value.getBoundingClientRect()
  const px = event.clientX - rect.left
  const span = (width.value - pad.left - pad.right) / Math.max(1, props.data.length - 1)
  const i = Math.round((px - pad.left) / span)
  hover.value = i >= 0 && i < props.data.length ? i : null
}

const summary = computed(() => `Chart of ${props.series.map((s) => s.label).join(', ')} over ${props.data.length} points.`)
</script>

<template>
  <figure class="w-full">
    <figcaption class="mb-5 flex items-center justify-end gap-4 text-xs">
      <span v-for="s in props.series" :key="s.key" class="flex items-center gap-1.5">
        <span class="size-2 shrink-0 rounded-[2px]" :style="{ backgroundColor: s.color }" aria-hidden="true" />
        {{ s.label }}
      </span>
    </figcaption>
    <div ref="box" class="relative w-full text-xs" :style="{ height: `${props.height}px` }" @mousemove="onMove" @mouseleave="hover = null">
      <svg v-if="width > 0" :width="width" :height="props.height" role="img" :aria-label="summary" class="overflow-visible">
        <defs>
          <linearGradient v-for="s in paths" :id="`fill-${s.key}`" :key="s.key" x1="0" x2="0" y1="0" y2="1">
            <stop offset="5%" :stop-color="s.color" stop-opacity="0.36" />
            <stop offset="95%" :stop-color="s.color" stop-opacity="0.04" />
          </linearGradient>
        </defs>
        <line
          v-for="(gy, gi) in grid"
          :key="gi"
          :x1="pad.left"
          :x2="width - pad.right"
          :y1="gy"
          :y2="gy"
          class="stroke-border"
          stroke-opacity="0.5"
        />
        <template v-for="(row, i) in props.data" :key="`x-${i}`">
          <text v-if="i % labelEvery === 0" :x="x(i)" :y="props.height - 6" text-anchor="middle" class="fill-muted-foreground">
            {{ fmtX(String(row[props.xKey])) }}
          </text>
        </template>
        <g v-for="s in paths" :key="s.key">
          <path v-if="s.isArea" :d="s.area" :fill="`url(#fill-${s.key})`" />
          <path :d="s.line" fill="none" :stroke="s.color" :stroke-width="s.isArea ? 1.25 : 1.4" />
        </g>
      </svg>
      <div
        v-if="hover !== null && props.data[hover]"
        class="border-border/50 bg-background pointer-events-none absolute top-2 grid w-50 min-w-32 items-start gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs shadow-xl"
        :style="{ left: `${Math.min(Math.max(0, x(hover) + 12), Math.max(0, width - 210))}px` }"
      >
        <div class="font-medium">{{ fmtTipX(String(props.data[hover]![props.xKey])) }}</div>
        <div class="grid gap-1.5">
          <div v-for="s in props.series" :key="s.key" class="flex w-full items-stretch gap-2">
            <span class="w-1 shrink-0 rounded-[2px]" :style="{ backgroundColor: s.color }" aria-hidden="true" />
            <div class="flex flex-1 items-center justify-between leading-none">
              <span class="text-muted-foreground">{{ s.label }}</span>
              <span class="text-foreground font-mono font-medium tabular-nums">{{ fmtY(Number(props.data[hover]![s.key]) || 0) }}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  </figure>
</template>
