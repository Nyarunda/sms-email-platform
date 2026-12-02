<script setup lang="ts">
import {
  Alert,
  AreaChart,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  EmptyState,
  formatKes,
  formatNumber,
  formatPercent,
  NativeSelect,
  PageHeader,
  Skeleton,
  StatCard,
} from '@stemic/ui'
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { useResource } from '../composables/useResource'
import type { Channel, DailyStats, StatsSummary } from '../types'

/** How much you sent and spent over a period, and how well it was delivered. */
const route = useRoute()
const router = useRouter()

/** Days in "this month" so far, counting today. */
const monthDays = new Date().getDate()
const PERIODS = [
  { value: 'month', label: 'This month', days: monthDays },
  { value: '7', label: 'Last 7 days', days: 7 },
  { value: '30', label: 'Last 30 days', days: 30 },
  { value: '90', label: 'Last 3 months', days: 90 },
  { value: '365', label: 'Last 12 months', days: 365 },
]
const CHANNELS: { value: 'all' | Channel; label: string }[] = [
  { value: 'all', label: 'All channels' },
  { value: 'sms', label: 'SMS' },
  { value: 'email', label: 'Email' },
  { value: 'whatsapp', label: 'WhatsApp' },
]
const period = ref(PERIODS.some((p) => p.value === route.query.period) ? String(route.query.period) : 'month')
const channel = ref<string>(CHANNELS.some((c) => c.value === route.query.channel) ? String(route.query.channel) : 'all')
const days = computed(() => PERIODS.find((p) => p.value === period.value)?.days ?? 30)

const summary = useResource(() => api.get<StatsSummary>('/v1/stats/summary', { days: days.value }), null as StatsSummary | null)
const daily = useResource(
  () => api.get<DailyStats>('/v1/stats/daily', { days: days.value, channel: channel.value === 'all' ? undefined : channel.value }),
  null as DailyStats | null,
)
watch([period, channel], () => {
  void router.replace({ query: { period: period.value, channel: channel.value } })
  void summary.reload()
  void daily.reload()
})

/** Totals for the chosen channel(s). */
const totals = computed(() => {
  const s = summary.data.value
  if (!s) return null
  const list = channel.value === 'all' ? Object.values(s.channels) : [s.channels[channel.value as Channel]]
  const sum = (k: keyof (typeof list)[number]) => list.reduce((acc, c) => acc + (Number(c[k]) || 0), 0)
  return {
    messages: sum('messages'),
    delivered: sum('delivered'),
    undelivered: sum('undelivered'),
    failed: sum('failed'),
    spent: sum('credits_spent'),
    bought: sum('credits_bought'),
    paid: sum('amount_paid_kes'),
  }
})
/** Of the messages a network reported on, how many arrived. */
const deliveryRate = computed(() => {
  const t = totals.value
  if (!t) return null
  const reported = t.delivered + t.undelivered
  return reported ? (t.delivered / reported) * 100 : null
})
/** Failed to send at all, or reported not delivered. */
const problemRate = computed(() => {
  const t = totals.value
  return t && t.messages ? ((t.failed + t.undelivered) / t.messages) * 100 : null
})
const series = computed(() => daily.data.value?.series ?? [])
const busiest = computed(() => series.value.reduce<(typeof series.value)[number] | null>((top, d) => (!top || d.messages > top.messages ? d : top), null))
const average = computed(() => (series.value.length ? (totals.value?.messages ?? 0) / days.value : 0))

const shortDay = (day: string) => new Date(`${day}T00:00:00`).toLocaleDateString('en-KE', { day: 'numeric', month: 'short' })
const longDay = (day: string) => new Date(`${day}T00:00:00`).toLocaleDateString('en-KE', { weekday: 'short', day: 'numeric', month: 'long', year: 'numeric' })
const label = computed(() => PERIODS.find((p) => p.value === period.value)?.label ?? '')
</script>

<template>
  <PageHeader title="Usage" description="What you sent and spent, and how well it was delivered. Days follow Kenyan time.">
    <template #actions>
      <NativeSelect v-model="channel" size="sm" class="w-40" :options="CHANNELS" aria-label="Channel" />
      <NativeSelect v-model="period" size="sm" class="w-40" :options="PERIODS" aria-label="Period" />
    </template>
  </PageHeader>

  <Alert v-if="summary.error.value" variant="destructive">{{ summary.error.value }}</Alert>
  <div v-else-if="!totals" class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4"><Skeleton v-for="i in 4" :key="i" class="h-36 rounded-xl" /></div>
  <template v-else>
    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard label="Messages" :value="formatNumber(totals.messages)" :footer="label" :hint="`${formatNumber(Math.round(average * 10) / 10)} a day on average`" />
      <StatCard label="Busiest day" :value="busiest ? formatNumber(busiest.messages) : '—'" :footer="busiest ? longDay(busiest.day) : 'No messages yet'" />
      <StatCard label="Delivery rate" :value="formatPercent(deliveryRate)" :footer="`${formatNumber(totals.delivered)} confirmed delivered`" :hint="deliveryRate === null ? 'Waiting for delivery reports' : undefined" />
      <StatCard label="Credits used" :value="formatNumber(totals.spent)" :footer="`${formatNumber(totals.bought)} bought · ${formatKes(totals.paid)} paid`" />
    </div>

    <Card class="mt-4">
      <CardHeader>
        <CardTitle>Daily messages</CardTitle>
        <CardDescription>{{ label }} · {{ CHANNELS.find((c) => c.value === channel)?.label }}</CardDescription>
      </CardHeader>
      <CardContent>
        <Skeleton v-if="daily.loading.value" class="h-80" />
        <EmptyState v-else-if="!series.length" title="Nothing sent in this period" description="Pick a longer period, or send a message." />
        <AreaChart
          v-else
          :data="series as unknown as Record<string, string | number>[]"
          x-key="day"
          :format-x="shortDay"
          :format-tooltip-x="longDay"
          :series="[
            { key: 'messages', label: 'Sent', color: 'var(--chart-1)' },
            { key: 'delivered', label: 'Delivered', color: 'var(--chart-2)' },
            { key: 'failed', label: 'Failed', color: 'var(--chart-3)' },
          ]"
        />
      </CardContent>
    </Card>

    <div class="mt-4 grid gap-4 lg:grid-cols-2">
      <Card>
        <CardHeader>
          <CardTitle>Problem rate</CardTitle>
          <CardDescription>Messages that failed to send or were reported not delivered.</CardDescription>
        </CardHeader>
        <CardContent class="grid gap-3">
          <p class="text-3xl font-medium tabular-nums" :class="(problemRate ?? 0) > 5 ? 'text-destructive' : ''">{{ formatPercent(problemRate) }}</p>
          <div class="bg-muted relative h-2 overflow-hidden rounded-full">
            <div class="absolute inset-y-0 left-0 rounded-full" :class="(problemRate ?? 0) > 5 ? 'bg-destructive' : 'bg-primary'" :style="{ width: `${Math.min(problemRate ?? 0, 20) * 5}%` }" />
            <div class="bg-foreground/40 absolute inset-y-0 w-px" style="left: 25%" title="5% guide" />
          </div>
          <p class="text-muted-foreground text-sm">
            {{ formatNumber(totals.failed) }} failed · {{ formatNumber(totals.undelivered) }} not delivered.
            Keep it under 5%: a high rate usually means old or mistyped numbers. Clean your contact list, and remove people who stopped replying.
          </p>
        </CardContent>
      </Card>
      <Card>
        <CardHeader>
          <CardTitle>What the numbers mean</CardTitle>
        </CardHeader>
        <CardContent class="text-muted-foreground grid gap-2 text-sm">
          <p><strong class="text-foreground">Sent</strong>: the network or mail server accepted the message from us. It's charged then.</p>
          <p><strong class="text-foreground">Delivered</strong>: the network confirmed it reached the phone (SMS), or the receiving mail server took it (email). It doesn't mean it was read.</p>
          <p><strong class="text-foreground">Failed</strong>: it couldn't be sent at all, for example an invalid number. Failed messages are refunded.</p>
          <p><strong class="text-foreground">Not delivered</strong>: sent, but the network reported the phone was off, out of range or the number doesn't exist. Not refunded, since the network still charged.</p>
        </CardContent>
      </Card>
    </div>
  </template>
</template>
