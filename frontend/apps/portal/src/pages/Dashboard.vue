<script setup lang="ts">
import {
  Alert,
  AreaChart,
  BarList,
  Badge,
  Button,
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  EmptyState,
  formatKes,
  formatNumber,
  formatPercent,
  formatRelative,
  NativeSelect,
  PageHeader,
  Skeleton,
  StatCard,
} from '@stemic/ui'
import { Bell, Mail, MessageCircle, MessageSquare, Plus, Send } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Account, DailyStats, Notification, StatsSummary } from '../types'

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
const notifications = useResource(
  () => (session.can('notifications:read') ? api.get<Notification[]>('/v1/account/notifications') : Promise.resolve([])),
  [] as Notification[],
)
watch(days, () => {
  void summary.reload()
  void daily.reload()
})

const channels = computed(() => summary.data.value?.channels)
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
const spend = computed(() => {
  const c = channels.value
  if (!c) return []
  return [
    { label: 'SMS', value: c.sms.credits_spent, color: 'var(--chart-1)' },
    { label: 'Email', value: c.email.credits_spent, color: 'var(--chart-2)' },
    { label: 'WhatsApp', value: c.whatsapp.credits_spent, color: 'var(--chart-3)' },
  ]
})
const paid = computed(() => {
  const c = channels.value
  return c ? c.sms.amount_paid_kes + c.email.amount_paid_kes + c.whatsapp.amount_paid_kes : 0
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
</script>

<template>
  <PageHeader :title="`Hello, ${session.displayName}`" description="Your balances and how your messages are doing.">
    <template #actions>
      <NativeSelect
        v-model="days"
        class="w-36"
        :options="[
          { value: '7', label: 'Last 7 days' },
          { value: '30', label: 'Last 30 days' },
          { value: '90', label: 'Last 90 days' },
        ]"
        aria-label="Period"
      />
      <Button v-if="session.can('topups:create')" variant="outline" @click="router.push({ name: 'buy' })"><Plus /> Buy credits</Button>
      <Button v-if="session.can('sms:send') || session.can('email:send')" @click="router.push({ name: 'send' })"><Send /> Send</Button>
    </template>
  </PageHeader>

  <Alert v-if="lowBalance" variant="warning" class="mb-4">
    <Bell />
    <div class="col-start-2 flex flex-wrap items-center justify-between gap-2">
      <span>{{ lowBalance }}</span>
      <Button v-if="session.can('topups:create')" size="sm" variant="outline" @click="router.push({ name: 'buy' })">Top up</Button>
    </div>
  </Alert>

  <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
    <template v-if="account.loading.value">
      <Skeleton v-for="i in 4" :key="i" class="h-36 rounded-xl" />
    </template>
    <template v-else-if="account.data.value">
      <StatCard
        label="SMS credits"
        :icon="MessageSquare"
        :value="formatNumber(account.data.value.sms_credits)"
        :footer="channels ? `${formatNumber(channels.sms.sent)} sent` : undefined"
        :hint="`Account number ${account.data.value.account_number}`"
      />
      <StatCard
        label="Email credits"
        :icon="Mail"
        :value="formatNumber(account.data.value.email_credits)"
        :footer="channels ? `${formatNumber(channels.email.sent)} sent` : undefined"
        :hint="`Paybill account ${account.data.value.account_number}E`"
      />
      <StatCard
        label="WhatsApp credits"
        :icon="MessageCircle"
        :value="formatNumber(account.data.value.whatsapp_credits)"
        :footer="channels ? `${formatNumber(channels.whatsapp.sent)} sent` : undefined"
        hint="Charged per template message"
      />
      <StatCard
        label="Delivery rate"
        :value="formatPercent(deliveryRate)"
        :footer="`${formatNumber(totalSent)} messages sent`"
        :hint="`Last ${days} days, from delivery reports`"
      />
    </template>
    <Alert v-else-if="account.error.value" variant="destructive" class="sm:col-span-2 xl:col-span-4">{{ account.error.value }}</Alert>
  </div>

  <div v-if="session.can('stats:read')" class="mt-4 grid gap-4 lg:grid-cols-3">
    <Card class="lg:col-span-2">
      <CardHeader>
        <CardTitle>Messages</CardTitle>
        <CardDescription>Sent and delivered per day</CardDescription>
      </CardHeader>
      <CardContent>
        <Skeleton v-if="daily.loading.value" class="h-60" />
        <EmptyState
          v-else-if="!daily.data.value?.series.length"
          title="No messages in this period"
          description="Send your first message to see activity here."
        />
        <AreaChart
          v-else
          :data="daily.data.value.series as unknown as Record<string, string | number>[]"
          x-key="day"
          :format-x="shortDay"
          :series="[
            { key: 'sent', label: 'Sent', color: 'var(--chart-1)' },
            { key: 'delivered', label: 'Delivered', color: 'var(--chart-2)' },
            { key: 'failed', label: 'Failed', color: 'var(--chart-5)' },
          ]"
        />
      </CardContent>
    </Card>

    <div class="grid gap-4">
      <Card>
        <CardHeader>
          <CardTitle>Credits spent</CardTitle>
          <CardDescription>Last {{ days }} days</CardDescription>
          <CardAction><Badge variant="outline">{{ formatKes(paid) }} paid</Badge></CardAction>
        </CardHeader>
        <CardContent>
          <Skeleton v-if="summary.loading.value" class="h-24" />
          <BarList v-else :items="spend" />
        </CardContent>
      </Card>
      <Card v-if="session.can('notifications:read')">
        <CardHeader>
          <CardTitle>Notifications</CardTitle>
        </CardHeader>
        <CardContent>
          <p v-if="!notifications.data.value.length" class="text-muted-foreground text-sm">All quiet.</p>
          <ul v-else class="grid gap-3">
            <li v-for="note in notifications.data.value.slice(0, 5)" :key="note.id" class="grid gap-0.5 text-sm">
              <span>{{ note.message }}</span>
              <span class="text-muted-foreground text-xs">{{ formatRelative(note.created_at) }}</span>
            </li>
          </ul>
        </CardContent>
      </Card>
    </div>
  </div>
</template>
