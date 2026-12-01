<script setup lang="ts">
import { Alert, Badge, Button, DataTable, Dialog, formatDate, FormField, Input, PageHeader, smsSegments, Textarea, toast, type Column } from '@stemic/ui'
import { MessageSquareReply, RefreshCw, Search, X } from 'lucide-vue-next'
import { computed, onBeforeUnmount, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { InboundMessage } from '../types'

/** Replies and messages people send in: to your numbers, keywords and WhatsApp. */
const route = useRoute()
const router = useRouter()
const session = useSession()
const PAGE = 50
const from = ref(typeof route.query.from === 'string' ? route.query.from : '')
const query = () => ({ limit: PAGE, from: from.value.trim() || undefined })
const inbox = useResource(() => api.get<InboundMessage[]>('/v1/inbound', query()), [] as InboundMessage[])
const older = ref<InboundMessage[]>([])
const rows = computed(() => [...inbox.data.value, ...older.value])
const more = computed(() => (older.value.length ? older.value.length % PAGE === 0 : inbox.data.value.length === PAGE))

function search() {
  older.value = []
  void router.replace({ query: from.value.trim() ? { from: from.value.trim() } : {} })
  void inbox.reload()
}
function clear() {
  from.value = ''
  search()
}
function showPerson(number: string) {
  from.value = number
  search()
}
async function loadMore() {
  const last = rows.value[rows.value.length - 1]
  if (!last) return
  const page = await run(() => api.get<InboundMessage[]>('/v1/inbound', { ...query(), before_id: last.id }))
  if (page) older.value = [...older.value, ...page]
}
// New messages show up on their own while the page is open.
const timer = setInterval(() => {
  if (!older.value.length && !inbox.loading.value) void inbox.reload()
}, 15000)
onBeforeUnmount(() => clearInterval(timer))

const actionText: Record<string, string> = { received: 'Received', subscribed: 'Joined', opted_out: 'Opted out', unmatched: 'Unmatched' }
const actionVariant = (a: string) => (a === 'opted_out' ? 'destructive' : a === 'subscribed' ? 'success' : 'secondary')

// ---- Reply ----
const replying = ref<InboundMessage | null>(null)
const reply = ref('')
const busy = ref(false)
const error = ref<string | null>(null)
const parts = computed(() => smsSegments(reply.value).segments)
const canReply = (m: InboundMessage) => m.channel === 'sms' && !m.premium && m.action !== 'opted_out' && session.can('sms:send')
function openReply(m: InboundMessage) {
  replying.value = m
  reply.value = ''
  error.value = null
}
async function sendReply() {
  const m = replying.value
  if (!m) return
  busy.value = true
  error.value = null
  try {
    await api.post(`/v1/inbound/${m.id}/reply`, { message: reply.value })
    replying.value = null
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
  if (!error.value) toast.success(`Reply sent to ${m.from_number}`)
}

const columns: Column[] = [
  { key: 'received_at', label: 'Received' },
  { key: 'from_number', label: 'From' },
  { key: 'text', label: 'Message' },
  { key: 'number', label: 'To' },
  { key: 'action', label: '' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="Inbox" description="Messages people send to your numbers, keywords and WhatsApp. New ones appear by themselves.">
    <template #actions>
      <Button size="sm" variant="outline" :loading="inbox.loading.value" @click="search"><RefreshCw /> Refresh</Button>
    </template>
  </PageHeader>

  <form class="mb-4 flex flex-wrap items-center gap-2" @submit.prevent="search">
    <Input v-model="from" placeholder="Show one person: 0712345678" class="w-72" aria-label="Phone number" />
    <Button type="submit" size="sm" variant="outline"><Search /> Show</Button>
    <Button v-if="route.query.from" type="button" size="sm" variant="ghost" @click="clear"><X /> Everyone</Button>
  </form>

  <Alert v-if="inbox.error.value" variant="destructive">{{ inbox.error.value }}</Alert>
  <DataTable
    v-else
    :columns="columns"
    :rows="rows"
    :loading="inbox.loading.value && !rows.length"
    empty-title="Nothing here yet"
    empty-description="When people text your number or keyword, or reply on WhatsApp, it shows here. Set up keywords to get started."
  >
    <template #cell-received_at="{ row }"><span class="whitespace-nowrap">{{ formatDate((row as InboundMessage).received_at) }}</span></template>
    <template #cell-from_number="{ row }">
      <button type="button" class="font-medium hover:underline" :title="`Show only ${(row as InboundMessage).from_number}`" @click="showPerson((row as InboundMessage).from_number)">
        {{ (row as InboundMessage).from_number }}
      </button>
      <Badge v-if="(row as InboundMessage).channel === 'whatsapp'" variant="success" class="ml-1">WhatsApp</Badge>
    </template>
    <template #cell-text="{ row }">
      <span class="line-clamp-3 max-w-lg whitespace-pre-wrap">{{ (row as InboundMessage).text }}</span>
    </template>
    <template #cell-number="{ row }">
      <span class="font-mono text-xs">{{ (row as InboundMessage).number }}</span>
      <div v-if="(row as InboundMessage).keyword" class="text-muted-foreground text-xs">Keyword {{ (row as InboundMessage).keyword }}</div>
    </template>
    <template #cell-action="{ row }">
      <Badge v-if="(row as InboundMessage).action !== 'received'" :variant="actionVariant((row as InboundMessage).action)">{{ actionText[(row as InboundMessage).action] ?? (row as InboundMessage).action }}</Badge>
      <Badge v-if="(row as InboundMessage).premium" variant="warning" class="ml-1">Premium</Badge>
    </template>
    <template #cell-actions="{ row }">
      <Button v-if="canReply(row as InboundMessage)" size="sm" variant="ghost" @click="openReply(row as InboundMessage)"><MessageSquareReply /> Reply</Button>
    </template>
  </DataTable>
  <div v-if="more" class="mt-4 flex justify-center"><Button variant="outline" size="sm" @click="loadMore">Show older</Button></div>

  <Dialog :open="!!replying" :title="`Reply to ${replying?.from_number ?? ''}`" :description="replying ? `Sent from ${replying.number}, the number they texted, so it stays in the same conversation on their phone. Charged like any SMS.` : undefined" @update:open="(v) => !v && (replying = null)">
    <form id="reply-form" class="grid gap-3" @submit.prevent="sendReply">
      <div v-if="replying" class="bg-muted/40 rounded-lg border p-3 text-sm whitespace-pre-wrap">{{ replying.text }}</div>
      <FormField label="Your reply" for="reply-text" :hint="`${reply.length} characters · ${parts} SMS part${parts === 1 ? '' : 's'} · up to 459 characters`">
        <Textarea id="reply-text" v-model="reply" rows="4" maxlength="459" required autofocus />
      </FormField>
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
    </form>
    <template #footer>
      <Button variant="outline" @click="replying = null">Cancel</Button>
      <Button type="submit" form="reply-form" :loading="busy" :disabled="!reply.trim()">Send reply</Button>
    </template>
  </Dialog>
</template>
