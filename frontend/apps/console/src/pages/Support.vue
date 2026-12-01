<script setup lang="ts">
import { Alert, Badge, Button, Card, CardContent, CardDescription, CardHeader, CardTitle, confirm, DataTable, formatDate, Input, PageHeader, type Column } from '@stemic/ui'
import { Search, ShieldOff } from 'lucide-vue-next'
import { ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run } from '../composables/useResource'
import { statusVariant } from '../status'
import type { FoundMessage, Suppression } from '../types'

/**
 * "A customer says they never got our SMS." Type their number or email to see
 * every message sent to it, from every company, and whether it's on the
 * do-not-send list.
 */
const route = useRoute()
const router = useRouter()
const query = ref(typeof route.query.q === 'string' ? route.query.q : '')
const searched = ref<string | null>(null)
const messages = ref<FoundMessage[]>([])
const blocked = ref<Suppression[]>([])
const loading = ref(false)
const error = ref<string | null>(null)

async function search() {
  const q = query.value.trim()
  if (!q) return
  loading.value = true
  error.value = null
  try {
    const found = await api.get<{ recipient: string; messages: FoundMessage[] }>('/admin/messages', { recipient: q })
    searched.value = found.recipient
    messages.value = found.messages
    blocked.value = await api.get<Suppression[]>('/admin/suppressions', { recipient: found.recipient })
    void router.replace({ query: { q } })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
    searched.value = null
  } finally {
    loading.value = false
  }
}
if (query.value) void search()

const reasonText: Record<string, string> = {
  bounce: 'The address bounced',
  complaint: 'They reported spam',
  manual: 'Added by staff',
}
async function unblock(s: Suppression) {
  if (
    !(await confirm({
      title: `Allow messages to ${s.recipient} again?`,
      description: "Only do this when they've asked for it: sending to people who opted out or complained harms delivery for every company.",
      confirmLabel: 'Allow again',
    }))
  )
    return
  if (await run(() => api.del(`/admin/suppressions/${s.channel}/${encodeURIComponent(s.recipient)}`), 'Removed from the do-not-send list')) {
    blocked.value = blocked.value.filter((b) => !(b.channel === s.channel && b.recipient === s.recipient))
  }
}

const columns: Column[] = [
  { key: 'created_at', label: 'Sent' },
  { key: 'client_name', label: 'Company' },
  { key: 'channel', label: 'Channel' },
  { key: 'status', label: 'Status' },
  { key: 'delivery_status', label: 'Delivery' },
  { key: 'detail', label: 'What the network said' },
]
const channelName = (c: string) => (c === 'sms' ? 'SMS' : c === 'email' ? 'Email' : c === 'whatsapp' ? 'WhatsApp' : c)
</script>

<template>
  <PageHeader title="Find messages" description="Everything sent to one phone number or email address, from every company." />

  <form class="mb-4 flex flex-wrap gap-2" @submit.prevent="search">
    <Input v-model="query" placeholder="0712345678, +254712345678 or name@example.com" class="w-96 max-w-full" aria-label="Phone number or email" autofocus />
    <Button type="submit" :loading="loading"><Search /> Search</Button>
  </form>

  <Alert v-if="error" variant="destructive">{{ error }}</Alert>

  <template v-if="searched">
    <Card v-if="blocked.length" class="mb-4">
      <CardHeader>
        <CardTitle class="flex items-center gap-2"><ShieldOff class="size-4" /> On the do-not-send list</CardTitle>
        <CardDescription>Messages to {{ searched }} are skipped (and not charged) on these channels.</CardDescription>
      </CardHeader>
      <CardContent class="grid gap-2">
        <div v-for="s in blocked" :key="s.channel" class="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-sm">
          <span>
            <strong>{{ channelName(s.channel) }}</strong>: {{ reasonText[s.reason] ?? s.reason }} on {{ formatDate(s.created_at) }}
            <span v-if="s.detail" class="text-muted-foreground">({{ s.detail }})</span>
          </span>
          <Button size="sm" variant="outline" @click="unblock(s)">Allow again</Button>
        </div>
      </CardContent>
    </Card>

    <DataTable :columns="columns" :rows="messages" :loading="loading" :empty-title="`Nothing was sent to ${searched}`" empty-description="In the last messages kept, from the companies you can see.">
      <template #cell-created_at="{ row }"><span class="whitespace-nowrap">{{ formatDate((row as FoundMessage).created_at) }}</span></template>
      <template #cell-client_name="{ row }">
        <RouterLink :to="{ name: 'company', params: { id: (row as FoundMessage).client_id } }" class="font-medium hover:underline">{{ (row as FoundMessage).client_name }}</RouterLink>
      </template>
      <template #cell-channel="{ row }">{{ channelName((row as FoundMessage).channel) }}</template>
      <template #cell-status="{ row }"><Badge :variant="statusVariant((row as FoundMessage).status)">{{ (row as FoundMessage).status }}</Badge></template>
      <template #cell-delivery_status="{ row }">
        <Badge v-if="(row as FoundMessage).delivery_status" :variant="statusVariant((row as FoundMessage).delivery_status!)">{{ (row as FoundMessage).delivery_status }}</Badge>
        <span v-else class="text-muted-foreground">No report yet</span>
      </template>
      <template #cell-detail="{ row }">
        <span class="text-muted-foreground text-xs">{{ (row as FoundMessage).last_error || (row as FoundMessage).delivery_detail || '' }}</span>
      </template>
    </DataTable>
  </template>
</template>
