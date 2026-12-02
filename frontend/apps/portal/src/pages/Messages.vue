<script setup lang="ts">
import {
  Badge,
  Button,
  Card,
  CardContent,
  DataTable,
  formatDate,
  Input,
  NativeSelect,
  PageHeader,
  type Column,
} from '@stemic/ui'
import { Download, Search } from 'lucide-vue-next'
import { reactive, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Message, MessagePage } from '../types'
import { statusVariant } from '../status'

// The dashboard's "needs a look" opens this filtered (?status=failed).
const route = useRoute()
const filters = reactive({
  channel: typeof route.query.channel === 'string' ? route.query.channel : '',
  status: typeof route.query.status === 'string' ? route.query.status : '',
  recipient: typeof route.query.recipient === 'string' ? route.query.recipient : '',
  days: '30',
})
const before = ref<number | null>(null)
const pages = ref<number[]>([])

const list = useResource(
  () =>
    api.get<MessagePage>('/v1/messages', {
      channel: filters.channel,
      status: filters.status,
      recipient: filters.recipient.trim(),
      days: filters.days,
      limit: 50,
      before_id: before.value,
    }),
  { messages: [], next_before_id: null } as MessagePage,
)

function search() {
  before.value = null
  pages.value = []
  void list.reload()
}
function next() {
  if (list.data.value.next_before_id === null) return
  pages.value.push(before.value ?? 0)
  before.value = list.data.value.next_before_id
  void list.reload()
}
function previous() {
  const last = pages.value.pop()
  before.value = last ? last : null
  void list.reload()
}
async function exportCsv() {
  const query = new URLSearchParams(
    Object.entries({ channel: filters.channel, status: filters.status, recipient: filters.recipient.trim(), days: filters.days }).filter(
      ([, v]) => v,
    ),
  )
  await run(() => api.download(`/v1/messages/export?${query}`, 'messages.csv'), 'Export downloaded')
}

const columns: Column[] = [
  { key: 'created_at', label: 'Created' },
  { key: 'channel', label: 'Channel' },
  { key: 'recipient', label: 'Recipient' },
  { key: 'status', label: 'Status' },
  { key: 'delivery_status', label: 'Delivery' },
  { key: 'credits', label: 'Credits', align: 'right' },
  { key: 'detail', label: 'Detail' },
]
</script>

<template>
  <PageHeader title="Messages" description="Every message you've sent, with its delivery status.">
    <template #actions>
      <Button size="sm" variant="outline" @click="exportCsv"><Download /> Export CSV</Button>
    </template>
  </PageHeader>

  <Card class="mb-4 py-4">
    <CardContent>
      <form class="grid gap-3 sm:grid-cols-2 lg:grid-cols-5" @submit.prevent="search">
        <NativeSelect
          v-model="filters.channel"
          aria-label="Channel"
          placeholder="All channels"
          :options="[
            { value: 'sms', label: 'SMS' },
            { value: 'email', label: 'Email' },
            { value: 'whatsapp', label: 'WhatsApp' },
          ]"
        />
        <NativeSelect
          v-model="filters.status"
          aria-label="Status"
          placeholder="Any status"
          :options="['queued', 'sending', 'sent', 'failed', 'unknown', 'cancelled'].map((s) => ({ value: s, label: s }))"
        />
        <Input v-model="filters.recipient" placeholder="Exact phone or email" aria-label="Recipient" />
        <NativeSelect
          v-model="filters.days"
          aria-label="Period"
          :options="[
            { value: '1', label: 'Today' },
            { value: '7', label: 'Last 7 days' },
            { value: '30', label: 'Last 30 days' },
            { value: '90', label: 'Last 90 days' },
          ]"
        />
        <Button type="submit"><Search /> Search</Button>
      </form>
    </CardContent>
  </Card>

  <DataTable
    :columns="columns"
    :rows="list.data.value.messages"
    :loading="list.loading.value"
    empty-title="No messages found"
    empty-description="Try a longer period or clear the filters."
  >
    <template #cell-created_at="{ row }">{{ formatDate((row as Message).created_at) }}</template>
    <template #cell-channel="{ row }"><span class="uppercase">{{ (row as Message).channel }}</span></template>
    <template #cell-recipient="{ row }">
      <RouterLink :to="{ name: 'batch', params: { id: (row as Message).batch_id } }" class="hover:underline">
        {{ (row as Message).recipient }}
      </RouterLink>
    </template>
    <template #cell-status="{ row }"><Badge :variant="statusVariant((row as Message).status)">{{ (row as Message).status }}</Badge></template>
    <template #cell-delivery_status="{ row }">
      <Badge v-if="(row as Message).delivery_status" :variant="statusVariant((row as Message).delivery_status!)">{{ (row as Message).delivery_status }}</Badge>
      <span v-else class="text-muted-foreground">—</span>
    </template>
    <template #cell-detail="{ row }">
      <span class="text-muted-foreground line-clamp-1 text-xs">{{ (row as Message).delivery_detail || (row as Message).last_error || '' }}</span>
    </template>
  </DataTable>
  <p v-if="list.error.value" class="text-destructive mt-2 text-sm">{{ list.error.value }}</p>

  <div class="mt-4 flex flex-wrap items-start justify-between gap-4">
    <p class="text-muted-foreground max-w-2xl text-xs">
      <strong>Sent</strong>: accepted by the network or mail server, and charged. <strong>Delivered</strong>: the network confirmed it reached the phone, or the
      receiving mail server took it; it doesn't mean it was read. <strong>Failed</strong>: couldn't be sent, and refunded.
    </p>
    <div class="flex gap-2">
    <Button variant="outline" size="sm" :disabled="!pages.length || list.loading.value" @click="previous">Newer</Button>
    <Button variant="outline" size="sm" :disabled="list.data.value.next_before_id === null || list.loading.value" @click="next">Older</Button>
    </div>
  </div>
</template>
