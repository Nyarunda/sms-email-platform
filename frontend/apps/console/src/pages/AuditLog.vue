<script setup lang="ts">
import { Badge, Button, DataTable, formatDate, Input, NativeSelect, PageHeader, type Column } from '@stemic/ui'
import { Search } from 'lucide-vue-next'
import { computed, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { AuditEntry, Company } from '../types'

/** Who did what, when: every change by staff, company users, API keys and the system. */
const route = useRoute()
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const companyOptions = computed(() => [{ value: '', label: 'All companies' }, ...companies.data.value.map((c) => ({ value: c.id, label: c.name }))])

const PAGE = 100
const clientId = ref(typeof route.query.client === 'string' ? route.query.client : '')
const action = ref('')
const query = () => ({ limit: PAGE, client_id: clientId.value || undefined, action: action.value.trim() || undefined })
const entries = useResource(() => api.get<AuditEntry[]>('/admin/audit-log', query()), [] as AuditEntry[])
const older = ref<AuditEntry[]>([])
const rows = computed(() => [...entries.data.value, ...older.value])
const more = computed(() => (older.value.length ? older.value.length % PAGE === 0 : entries.data.value.length === PAGE))

function search() {
  older.value = []
  void entries.reload()
}
async function loadMore() {
  const last = rows.value[rows.value.length - 1]
  if (!last) return
  const page = await run(() => api.get<AuditEntry[]>('/admin/audit-log', { ...query(), before_id: last.id }))
  if (page) older.value = [...older.value, ...page]
}

const actorLabel: Record<string, string> = { staff: 'Staff', client_user: 'Company user', api_key: 'API key', system: 'System' }
const actorVariant = (t: string) => (t === 'staff' ? 'default' : t === 'system' ? 'secondary' : 'outline')
/** "topup.create" -> "Topup: create". */
const actionLabel = (a: string) => {
  const [area, ...rest] = a.split('.')
  const words = (s: string) => s.replace(/_/g, ' ')
  return rest.length ? `${words(area!).replace(/^./, (c) => c.toUpperCase())}: ${words(rest.join('.'))}` : words(a)
}
const QUICK = [
  { value: '', label: 'Any action' },
  { value: 'topup', label: 'Top-ups' },
  { value: 'payment', label: 'Payment reviews' },
  { value: 'paybill', label: 'Paybill' },
  { value: 'client.', label: 'Company changes' },
  { value: 'staff.', label: 'Staff' },
  { value: 'provider', label: 'Providers' },
  { value: 'pricing', label: 'Pricing' },
  { value: 'sender_id', label: 'Sender IDs' },
  { value: 'api_key', label: 'API keys' },
]
const columns: Column[] = [
  { key: 'created_at', label: 'When' },
  { key: 'actor', label: 'Who' },
  { key: 'action', label: 'What' },
  { key: 'client', label: 'Company' },
  { key: 'details', label: 'Details' },
]
</script>

<template>
  <PageHeader title="Audit log" description="Every change, who made it and when. Nothing here can be edited or deleted." />

  <form class="bg-card mb-4 flex flex-wrap items-end gap-2 rounded-xl border p-3" @submit.prevent="search">
    <NativeSelect v-model="clientId" :options="companyOptions" class="w-56" />
    <NativeSelect v-model="action" :options="QUICK" class="w-48" />
    <Input v-model="action" placeholder="or type an action, e.g. staff.login" class="w-64" aria-label="Action starts with" />
    <Button type="submit" size="sm"><Search /> Search</Button>
  </form>

  <DataTable :columns="columns" :rows="rows" :loading="entries.loading.value" empty-title="No entries match">
    <template #cell-created_at="{ row }"><span class="whitespace-nowrap">{{ formatDate((row as AuditEntry).created_at) }}</span></template>
    <template #cell-actor="{ row }">
      <Badge :variant="actorVariant((row as AuditEntry).actor_type)">{{ actorLabel[(row as AuditEntry).actor_type] ?? (row as AuditEntry).actor_type }}</Badge>
      <span class="ml-1">{{ (row as AuditEntry).actor_name ?? '' }}</span>
    </template>
    <template #cell-action="{ row }">
      <span class="font-medium">{{ actionLabel((row as AuditEntry).action) }}</span>
      <div class="text-muted-foreground font-mono text-xs">{{ (row as AuditEntry).action }}</div>
    </template>
    <template #cell-client="{ row }">
      <RouterLink v-if="(row as AuditEntry).client_id" :to="{ name: 'company', params: { id: (row as AuditEntry).client_id! } }" class="hover:underline">
        {{ (row as AuditEntry).client_name ?? 'Company' }}
      </RouterLink>
      <span v-else class="text-muted-foreground">—</span>
    </template>
    <template #cell-details="{ row }">
      <code class="text-muted-foreground line-clamp-2 max-w-md text-xs break-all" :title="JSON.stringify((row as AuditEntry).details, null, 2)">{{ JSON.stringify((row as AuditEntry).details) }}</code>
    </template>
  </DataTable>
  <div v-if="more" class="mt-4 flex justify-center"><Button variant="outline" size="sm" @click="loadMore">Show older</Button></div>
</template>
