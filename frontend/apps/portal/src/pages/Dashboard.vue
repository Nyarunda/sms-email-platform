<script setup lang="ts">
import {
  Alert,
  AreaChart,
  Badge,
  Button,
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  DataTable,
  EmptyState,
  formatDate,
  formatNumber,
  formatPercent,
  NativeSelect,
  Skeleton,
  StatCard,
  type Column,
} from '@stemic/ui'
import { Bell, CheckCheck, Mail, MessageCircle, MessageSquare } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import { useSession } from '../stores/session'
import type { Account, DailyStats, Message, MessagePage, StatsSummary } from '../types'

const session = useSession()
const router = useRouter()
const days = ref('30')

const account = useResource(() => api.get<Account>('/v1/account'), null as Account | null)
const summary = useResource(
  () => (session.can('stats:read') ? api.get<StatsSummary>('/v1/stats/summary', { days: days.value }) : Promise.resolve(null)),
  null as StatsSummary | null,
)
const daily = useResource(
  () => (session.can('stats:read') ? api.get<DailyStats>('/v1/stats/daily', { days: days.value }) : Promise.resolve(null)),
  null as DailyStats | null,
)
const recent = useResource(
  () => (session.can('batches:read') ? api.get<MessagePage>('/v1/messages', { limit: 8 }) : Promise.resolve(null)),
  null as MessagePage | null,
)
watch(days, () => {
  void summary.reload()
  void daily.reload()
})

const channels = computed(() => summary.data.value?.channels)
const sent = (c: 'sms' | 'email' | 'whatsapp') => (channels.value ? `${formatNumber(channels.value[c].sent)} sent in the last ${days.value} days` : undefined)
const totalSent = computed(() => {
  const c = channels.value
  return c ? c.sms.sent + c.email.sent + c.whatsapp.sent : 0
})
const deliveryRate = computed(() => {
  const c = channels.value
  if (!c) return null
  const delivered = c.sms.delivered + c.email.delivered + c.whatsapp.delivered
  const reported = delivered + c.sms.undelivered + c.email.undelivered + c.whatsapp.undelivered
  return reported ? (delivered / reported) * 100 : null
})
const lowBalance = computed(() => {
  const a = account.data.value
  if (!a || a.billing_mode === 'postpaid') return null
  if (a.sms_credits <= a.sms_critical_at) return `SMS credits are very low (${formatNumber(a.sms_credits)} left).`
  if (a.sms_credits <= a.sms_warning_at) return `SMS credits are running low (${formatNumber(a.sms_credits)} left).`
  if (a.email_credits <= a.email_critical_at) return `Email credits are very low (${formatNumber(a.email_credits)} left).`
  return null
})
const shortDay = (day: string) => new Date(`${day}T00:00:00`).toLocaleDateString('en-KE', { day: 'numeric', month: 'short' })
const longDay = (day: string) => new Date(`${day}T00:00:00`).toLocaleDateString('en-KE', { day: 'numeric', month: 'long', year: 'numeric' })

const columns: Column[] = [
  { key: 'recipient', label: 'Recipient' },
  { key: 'channel', label: 'Channel' },
  { key: 'status', label: 'Status' },
  { key: 'delivery_status', label: 'Delivery' },
  { key: 'credits', label: 'Credits', align: 'right' },
  { key: 'created_at', label: 'Sent' },
]
</script>

<template>
  <div class="@container/main flex flex-col gap-4 md:gap-6">
    <Alert v-if="lowBalance" variant="warning">
      <Bell />
      <div class="col-start-2 flex flex-wrap items-center justify-between gap-2">
        <span>{{ lowBalance }}</span>
        <Button v-if="session.can('topups:create')" size="sm" variant="outline" @click="router.push({ name: 'buy' })">Top up</Button>
      </div>
    </Alert>

    <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <template v-if="account.loading.value">
        <Skeleton v-for="i in 4" :key="i" class="h-36 rounded-xl" />
      </template>
      <template v-else-if="account.data.value">
        <StatCard label="SMS credits" :icon="MessageSquare" :value="formatNumber(account.data.value.sms_credits)" :footer="sent('sms') ?? `Account ${account.data.value.account_number}`" />
        <StatCard label="Email credits" :icon="Mail" :value="formatNumber(account.data.value.email_credits)" :footer="sent('email') ?? `Account ${account.data.value.account_number}E`" />
        <StatCard label="WhatsApp credits" :icon="MessageCircle" :value="formatNumber(account.data.value.whatsapp_credits)" :footer="sent('whatsapp') ?? 'Charged per template message'" />
        <StatCard label="Delivery rate" :icon="CheckCheck" :value="formatPercent(deliveryRate)" :footer="`${formatNumber(totalSent)} messages sent in the last ${days} days`" />
      </template>
      <Alert v-else-if="account.error.value" variant="destructive" class="sm:col-span-2 xl:col-span-4">{{ account.error.value }}</Alert>
    </div>

    <Card v-if="session.can('stats:read')" class="@container/card">
      <CardHeader>
        <CardTitle class="leading-none">Message activity</CardTitle>
        <CardDescription>
          <span class="hidden @[540px]/card:block">Messages sent, delivered and failed for the last {{ days }} days</span>
          <span class="@[540px]/card:hidden">Last {{ days }} days</span>
        </CardDescription>
        <CardAction class="flex items-center gap-2">
          <NativeSelect
            v-model="days"
            size="sm"
            class="w-32"
            aria-label="Period"
            :options="[
              { value: '7', label: '7 days' },
              { value: '30', label: '30 days' },
              { value: '90', label: '3 months' },
            ]"
          />
          <Button v-if="session.can('batches:read')" variant="outline" size="sm" @click="router.push({ name: 'messages' })">View messages</Button>
        </CardAction>
      </CardHeader>
      <CardContent>
        <Skeleton v-if="daily.loading.value" class="h-80" />
        <EmptyState v-else-if="!daily.data.value?.series.length" title="No messages in this period" description="Send your first message to see activity here." />
        <AreaChart
          v-else
          :data="daily.data.value.series as unknown as Record<string, string | number>[]"
          x-key="day"
          :format-x="shortDay"
          :format-tooltip-x="longDay"
          :series="[
            { key: 'sent', label: 'Sent', color: 'var(--chart-1)' },
            { key: 'delivered', label: 'Delivered', color: 'var(--chart-2)' },
            { key: 'failed', label: 'Failed', color: 'var(--chart-3)' },
          ]"
        />
      </CardContent>
    </Card>

    <Card v-if="session.can('batches:read')">
      <CardHeader>
        <CardTitle class="leading-none">Recent messages</CardTitle>
        <CardDescription>The latest messages you sent, with their delivery status.</CardDescription>
        <CardAction>
          <Button variant="outline" size="sm" @click="router.push({ name: 'messages' })">View all</Button>
        </CardAction>
      </CardHeader>
      <CardContent class="pt-0">
        <DataTable :columns="columns" :rows="recent.data.value?.messages ?? []" :loading="recent.loading.value" empty-title="No messages yet" empty-description="Messages you send appear here.">
          <template #cell-recipient="{ row }">
            <RouterLink :to="{ name: 'batch', params: { id: (row as Message).batch_id } }" class="font-medium hover:underline">{{ (row as Message).recipient }}</RouterLink>
          </template>
          <template #cell-channel="{ row }"><Badge variant="outline" class="uppercase">{{ (row as Message).channel }}</Badge></template>
          <template #cell-status="{ row }"><Badge :variant="statusVariant((row as Message).status)">{{ (row as Message).status }}</Badge></template>
          <template #cell-delivery_status="{ row }">
            <Badge v-if="(row as Message).delivery_status" :variant="statusVariant((row as Message).delivery_status!)">{{ (row as Message).delivery_status }}</Badge>
            <span v-else class="text-muted-foreground">—</span>
          </template>
          <template #cell-created_at="{ row }"><span class="text-muted-foreground">{{ formatDate((row as Message).created_at) }}</span></template>
        </DataTable>
      </CardContent>
    </Card>
  </div>
</template>
