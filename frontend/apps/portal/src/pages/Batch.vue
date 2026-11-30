<script setup lang="ts">
import {
  Alert,
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  confirm,
  DataTable,
  formatDate,
  formatNumber,
  PageHeader,
  StatCard,
  type Column,
} from '@stemic/ui'
import { ArrowLeft, Ban, RefreshCw, RotateCcw } from 'lucide-vue-next'
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import { useSession } from '../stores/session'
import type { BatchStatus, Message, MessagePage } from '../types'

/** One send (to one or many people): what was sent, the totals, and each recipient's status. */
const route = useRoute()
const router = useRouter()
const session = useSession()
const id = computed(() => String(route.params.id))
const batch = useResource(() => api.get<BatchStatus>(`/v1/batches/${encodeURIComponent(id.value)}`), null as BatchStatus | null)

// Recipients, newest first, 100 at a time. 366 days is the longest the search allows.
const PAGE = 100
const recipients = useResource(
  () => api.get<MessagePage>('/v1/messages', { batch_id: id.value, days: 366, limit: PAGE }),
  { messages: [], next_before_id: null } as MessagePage,
)
const more = ref<Message[]>([])
const nextBefore = ref<number | null>(null)
watch(
  () => recipients.data.value,
  (page) => {
    more.value = []
    nextBefore.value = page.next_before_id
  },
)
const rows = computed(() => [...recipients.data.value.messages, ...more.value])
async function loadMore() {
  if (nextBefore.value === null) return
  const page = await run(() =>
    api.get<MessagePage>('/v1/messages', { batch_id: id.value, days: 366, limit: PAGE, before_id: nextBefore.value }),
  )
  if (page) {
    more.value = [...more.value, ...page.messages]
    nextBefore.value = page.next_before_id
  }
}

function reload() {
  void batch.reload()
  void recipients.reload()
}

// Keep refreshing while messages are still going out.
const timer = setInterval(() => {
  if (batch.data.value && !batch.data.value.finished && !batch.loading.value) reload()
}, 5000)
onBeforeUnmount(() => clearInterval(timer))
watch(id, reload)

const channelName = (c: string) => (c === 'sms' ? 'SMS' : c === 'email' ? 'Email' : c === 'whatsapp' ? 'WhatsApp' : c)
const canChange = computed(() => {
  const b = batch.data.value
  return !!b && session.can(b.channel === 'email' ? 'email:send' : b.channel === 'whatsapp' ? 'whatsapp:send' : 'sms:send')
})
const pending = computed(() => (batch.data.value ? batch.data.value.queued : 0))
const personalised = computed(() => !!batch.data.value?.personalised)

const columns = computed<Column[]>(() => [
  { key: 'recipient', label: 'Recipient' },
  ...(personalised.value ? [{ key: 'text', label: 'Message' }] : []),
  { key: 'status', label: 'Status' },
  { key: 'delivery_status', label: 'Delivery' },
  { key: 'credits', label: 'Credits', align: 'right' },
  { key: 'sent_at', label: 'Sent' },
  { key: 'detail', label: 'Detail' },
])

async function cancel() {
  if (!(await confirm({ title: 'Cancel unsent messages?', description: `${pending.value} message(s) not sent yet will be cancelled and their credits refunded.`, confirmLabel: 'Cancel them', destructive: true }))) return
  if (await run(() => api.post(`/v1/batches/${encodeURIComponent(id.value)}/cancel`), 'Cancelled and refunded')) reload()
}
async function retry() {
  if (!(await confirm({ title: 'Send the failed ones again?', description: 'They are charged again.', confirmLabel: 'Retry' }))) return
  const result = await run(() => api.post<{ batch_id: string }>(`/v1/batches/${encodeURIComponent(id.value)}/retry-failed`), 'Retry queued')
  if (result?.batch_id) await router.push({ name: 'batch', params: { id: result.batch_id } })
}
</script>

<template>
  <PageHeader
    title="Message details"
    :description="batch.data.value ? `${channelName(batch.data.value.channel)} · sent ${formatDate(batch.data.value.created_at)}` : undefined"
  >
    <template #actions>
      <Button size="sm" variant="ghost" @click="router.push({ name: 'messages' })"><ArrowLeft /> Messages</Button>
      <Button size="sm" variant="outline" :loading="batch.loading.value" @click="reload"><RefreshCw /> Refresh</Button>
      <Button size="sm" v-if="canChange && pending > 0" variant="outline" @click="cancel"><Ban /> Cancel unsent</Button>
      <Button size="sm" v-if="canChange && (batch.data.value?.failed ?? 0) > 0" @click="retry"><RotateCcw /> Retry failed</Button>
    </template>
  </PageHeader>

  <Alert v-if="batch.error.value" variant="destructive">{{ batch.error.value }}</Alert>
  <template v-else-if="batch.data.value">
    <Alert v-if="batch.data.value.approval_status === 'pending'" variant="warning" class="mb-4">
      This send is waiting for someone with approval rights to check it.
    </Alert>
    <Alert v-else-if="batch.data.value.approval_status === 'rejected'" variant="destructive" class="mb-4">
      Not approved: {{ batch.data.value.review_note }}. Credits were refunded.
    </Alert>

    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard label="Recipients" :value="formatNumber(batch.data.value.total)" :footer="`${formatNumber(batch.data.value.credits_charged)} credits charged`" />
      <StatCard label="Sent" :value="formatNumber(batch.data.value.sent)" :footer="`${formatNumber(batch.data.value.queued + batch.data.value.sending)} still queued`" />
      <StatCard label="Delivered" :value="formatNumber(batch.data.value.delivered)" :footer="`${formatNumber(batch.data.value.undelivered)} not delivered`" />
      <StatCard label="Failed" :value="formatNumber(batch.data.value.failed)" :footer="`${formatNumber(batch.data.value.cancelled)} cancelled · ${formatNumber(batch.data.value.unknown)} unknown`" />
    </div>

    <Card class="mt-4">
      <CardHeader>
        <CardTitle class="flex items-center gap-2">
          Message
          <Badge :variant="batch.data.value.finished ? 'success' : 'warning'">{{ batch.data.value.finished ? 'Finished' : 'Sending' }}</Badge>
        </CardTitle>
        <CardDescription v-if="personalised">Personalised: each person got their own version, shown in the list below.</CardDescription>
      </CardHeader>
      <CardContent>
        <dl class="grid gap-x-6 gap-y-3 text-sm sm:grid-cols-[8rem_1fr]">
          <dt class="text-muted-foreground">From</dt>
          <dd>{{ batch.data.value.from ?? 'Platform default' }}</dd>
          <template v-if="batch.data.value.subject">
            <dt class="text-muted-foreground">Subject</dt>
            <dd>{{ batch.data.value.subject }}</dd>
          </template>
          <template v-if="!personalised">
            <dt class="text-muted-foreground">{{ batch.data.value.channel === 'whatsapp' ? 'Template' : 'Text' }}</dt>
            <dd class="bg-muted/40 rounded-lg border p-3 break-words whitespace-pre-wrap">{{ batch.data.value.body }}</dd>
          </template>
        </dl>
      </CardContent>
    </Card>

    <Card class="mt-4">
      <CardHeader>
        <CardTitle>Recipients</CardTitle>
        <CardDescription>Each person's status, with the network's reason when a message didn't arrive.</CardDescription>
      </CardHeader>
      <CardContent>
        <DataTable :columns="columns" :rows="rows" :loading="recipients.loading.value" row-key="id" empty-title="No recipients">
          <template #cell-text="{ row }">
            <span class="line-clamp-2 max-w-md text-xs" :title="(row as Message).text">{{ (row as Message).text }}</span>
          </template>
          <template #cell-status="{ row }"><Badge :variant="statusVariant((row as Message).status)">{{ (row as Message).status }}</Badge></template>
          <template #cell-delivery_status="{ row }">
            <Badge v-if="(row as Message).delivery_status" :variant="statusVariant((row as Message).delivery_status!)">{{ (row as Message).delivery_status }}</Badge>
            <span v-else class="text-muted-foreground">—</span>
          </template>
          <template #cell-sent_at="{ row }">
            <span v-if="(row as Message).sent_at">{{ formatDate((row as Message).sent_at!) }}</span>
            <span v-else class="text-muted-foreground">—</span>
          </template>
          <template #cell-detail="{ row }">
            <span class="text-muted-foreground line-clamp-1 text-xs">{{ (row as Message).last_error || (row as Message).delivery_detail || '' }}</span>
          </template>
        </DataTable>
        <p v-if="recipients.error.value" class="text-destructive mt-2 text-sm">{{ recipients.error.value }}</p>
        <div v-if="nextBefore !== null" class="mt-4 flex justify-center">
          <Button variant="outline" size="sm" @click="loadMore">Show more</Button>
        </div>
      </CardContent>
    </Card>
  </template>
</template>
