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
  Dialog,
  FormField,
  Input,
  EmptyState,
  formatDate,
  formatNumber,
  formatPercent,
  NativeSelect,
  Skeleton,
  StatCard,
  toast,
  type Column,
} from '@stemic/ui'
import { AlertTriangle, Bell, CheckCheck, Circle, CircleCheck, Hourglass, Mail, MessageCircle, MessageSquare, Send, X } from 'lucide-vue-next'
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

// ---- Needs attention and the queue ----
const problems = computed(() => {
  const c = channels.value
  return c ? c.sms.failed + c.email.failed + c.whatsapp.failed + c.sms.undelivered + c.email.undelivered + c.whatsapp.undelivered : 0
})
const queued = computed(() => {
  const c = channels.value
  return c ? c.sms.queued + c.email.queued + c.whatsapp.queued : 0
})

// ---- Getting set up: a checklist until everything's done ----
const senderIds = useResource(() => (session.can('account:read') ? api.get<{ status: string }[]>('/v1/sender-ids') : Promise.resolve([])), [] as { status: string }[])
const domains = useResource(() => (session.can('account:read') ? api.get<{ status: string }[]>('/v1/email-domains') : Promise.resolve([])), [] as { status: string }[])
const contactCount = useResource(
  () => (session.can('contacts:manage') ? api.get<{ total: number }>('/v1/contacts', { limit: 1 }).then((p) => p.total) : Promise.resolve(0)),
  0,
)
const DISMISS_KEY = 'stemic.setup-dismissed'
const dismissed = ref(((): boolean => {
  try {
    return localStorage.getItem(DISMISS_KEY) === '1'
  } catch {
    return false
  }
})())
function dismissSetup() {
  dismissed.value = true
  try {
    localStorage.setItem(DISMISS_KEY, '1')
  } catch {
    // Private browsing: it just shows again next time.
  }
}
const steps = computed(() => {
  const a = account.data.value
  if (!a) return []
  return [
    { title: 'Add credits', text: 'Pay by M-Pesa or card. Credits never expire.', done: a.billing_mode === 'postpaid' || a.sms_credits + a.email_credits + a.whatsapp_credits > 0, to: '/billing/buy', action: 'Buy credits' },
    { title: 'Add your contacts', text: 'One at a time, or import a CSV from Excel.', done: contactCount.data.value > 0, to: '/contacts', action: 'Add contacts' },
    { title: 'Send your first message', text: 'Try it on your own phone first with "Send a test SMS".', done: totalSent.value > 0 || (recent.data.value?.messages.length ?? 0) > 0, to: '/send', action: 'Send a message' },
    { title: 'Get your own sender ID', text: 'Optional: messages show your name, like "ACME", instead of ours.', done: senderIds.data.value.some((s) => s.status === 'active'), to: '/settings', action: 'Learn how', optional: true },
    { title: 'Verify your email domain', text: 'Optional: send email from your own address.', done: domains.data.value.some((d) => d.status === 'verified'), to: '/settings', action: 'Learn how', optional: true },
  ]
})
const stepsLeft = computed(() => steps.value.filter((st) => !st.done).length)
const showSetup = computed(() => !dismissed.value && steps.value.length > 0 && steps.value.some((st) => !st.done && !st.optional))

// ---- Test SMS to yourself ----
const testOpen = ref(false)
const testTo = ref('')
const testBusy = ref(false)
async function sendTest() {
  testBusy.value = true
  try {
    const r = await api.post<{ batch_id?: string }>(
      '/v1/send',
      { channel: 'sms', to: [testTo.value.trim()], message: `Test from ${session.me?.client_name ?? 'Stemic'}: your account can send SMS.` },
      { 'Idempotency-Key': crypto.randomUUID() },
    )
    testOpen.value = false
    toast.success('Test SMS on its way')
    if (r.batch_id) await router.push({ name: 'batch', params: { id: r.batch_id } })
  } catch (err) {
    toast.error(err instanceof Error ? err.message : String(err))
  } finally {
    testBusy.value = false
  }
}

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

    <Card v-if="showSetup">
      <CardHeader>
        <CardTitle class="leading-none">Get ready to send</CardTitle>
        <CardDescription>{{ stepsLeft }} {{ stepsLeft === 1 ? 'step' : 'steps' }} left. This goes away once you're set up.</CardDescription>
        <CardAction class="flex items-center gap-1">
          <Button v-if="session.can('sms:send')" size="sm" variant="outline" @click="testOpen = true"><Send /> Send a test SMS</Button>
          <Button size="icon-sm" variant="ghost" aria-label="Hide the checklist" @click="dismissSetup"><X /></Button>
        </CardAction>
      </CardHeader>
      <CardContent class="grid gap-2 pt-0 sm:grid-cols-2 xl:grid-cols-5">
        <div v-for="st in steps" :key="st.title" class="flex flex-col gap-2 rounded-lg border p-3" :class="st.done ? 'bg-muted/40' : ''">
          <p class="flex items-center gap-2 text-sm font-medium">
            <CircleCheck v-if="st.done" class="text-success size-4" aria-label="Done" />
            <Circle v-else class="text-muted-foreground size-4" aria-label="To do" />
            {{ st.title }}
          </p>
          <p class="text-muted-foreground flex-1 text-xs">{{ st.text }}</p>
          <Button v-if="!st.done" size="xs" variant="outline" class="self-start" @click="router.push(st.to)">{{ st.action }}</Button>
        </div>
      </CardContent>
    </Card>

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

    <div v-if="channels && (problems || queued)" class="grid gap-4 sm:grid-cols-2">
      <button v-if="problems" type="button" class="bg-card hover:bg-muted/40 flex items-center gap-3 rounded-xl border p-4 text-left transition-colors" @click="router.push({ name: 'messages', query: { status: 'failed' } })">
        <AlertTriangle class="text-warning size-5 shrink-0" aria-hidden="true" />
        <span class="grid flex-1 gap-0.5">
          <span class="text-sm font-medium">{{ formatNumber(problems) }} {{ problems === 1 ? 'message needs' : 'messages need' }} a look</span>
          <span class="text-muted-foreground text-xs">Failed or not delivered in the last {{ days }} days. Usually wrong or switched-off numbers.</span>
        </span>
      </button>
      <div v-if="queued" class="bg-card flex items-center gap-3 rounded-xl border p-4">
        <Hourglass class="text-muted-foreground size-5 shrink-0" aria-hidden="true" />
        <span class="grid gap-0.5">
          <span class="text-sm font-medium">{{ formatNumber(queued) }} waiting to send</span>
          <span class="text-muted-foreground text-xs">Big sends go out steadily; scheduled ones wait for their time.</span>
        </span>
      </div>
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

  <Dialog v-model:open="testOpen" title="Send a test SMS" description="To your own phone, to see how messages arrive. Uses 1 SMS credit.">
    <form id="test-sms" class="grid gap-4" @submit.prevent="sendTest">
      <FormField label="Your phone number" for="test-to" required><Input id="test-to" v-model="testTo" required placeholder="0712345678" inputmode="tel" /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="testOpen = false">Cancel</Button>
      <Button type="submit" form="test-sms" :loading="testBusy">Send test</Button>
    </template>
  </Dialog>
</template>
