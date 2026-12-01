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
  DataTable,
  Dialog,
  formatKes,
  formatNumber,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  StatCard,
  type Column,
} from '@stemic/ui'
import { Pencil, Plus } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Company, PremiumRevenue, PremiumService } from '../types'

/**
 * Premium (charged) SMS: the recipient pays per message through their airtime
 * and the money is split between the company and Stemic.
 */
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const services = useResource(() => api.get<PremiumService[]>('/admin/premium-services'), [] as PremiumService[])
const companyName = (id: string) => companies.data.value.find((c) => c.id === id)?.name ?? 'Unknown company'
const companyOptions = computed(() => companies.data.value.map((c) => ({ value: c.id, label: c.name })))

const thisMonth = new Date().toISOString().slice(0, 7)
const month = ref(thisMonth)
const revenue = useResource(() => api.get<PremiumRevenue>('/admin/premium-revenue', { month: month.value }), null as PremiumRevenue | null)

const kindName = (k: string) => (k === 'subscription' ? 'Subscription' : 'On demand')
const percent = (bp: number) => `${(bp / 100).toFixed(bp % 100 ? 1 : 0)}%`

// ---- Create ----
const createOpen = ref(false)
const form = reactive({ clientId: '', name: '', number: '', keyword: '', kind: 'subscription', priceKes: '10', share: '50' })
async function create() {
  const body = {
    client_id: form.clientId,
    name: form.name.trim(),
    number: String(form.number).trim(),
    keyword: form.keyword.trim(),
    kind: form.kind,
    price_cents: Math.round(Number(form.priceKes) * 100),
    company_share_bp: Math.round(Number(form.share) * 100),
  }
  if (await run(() => api.post('/admin/premium-services', body), 'Service created')) {
    createOpen.value = false
    Object.assign(form, { clientId: '', name: '', number: '', keyword: '', kind: 'subscription', priceKes: '10', share: '50' })
    void services.reload()
  }
}

// ---- Edit ----
const editing = ref<PremiumService | null>(null)
const edit = reactive({ priceKes: '', share: '' })
function openEdit(s: PremiumService) {
  editing.value = s
  edit.priceKes = String(s.price_cents / 100)
  edit.share = String(s.company_share_bp / 100)
}
async function saveEdit() {
  const s = editing.value
  if (!s) return
  const body = { price_cents: Math.round(Number(edit.priceKes) * 100), company_share_bp: Math.round(Number(edit.share) * 100) }
  if (await run(() => api.patch(`/admin/premium-services/${s.id}`, body), 'Saved. New prices apply to messages sent from now on.')) {
    editing.value = null
    void services.reload()
  }
}
async function toggle(s: PremiumService) {
  if (await run(() => api.patch(`/admin/premium-services/${s.id}`, { is_active: !s.is_active }), s.is_active ? 'Paused' : 'Resumed')) void services.reload()
}

const columns: Column[] = [
  { key: 'name', label: 'Service' },
  { key: 'client_id', label: 'Company' },
  { key: 'kind', label: 'Kind' },
  { key: 'price_cents', label: 'Price', align: 'right' },
  { key: 'company_share_bp', label: 'Company share', align: 'right' },
  { key: 'active_subscribers', label: 'Subscribers', align: 'right' },
  { key: 'is_active', label: 'Status' },
  { key: 'actions', label: '', align: 'right' },
]
const revenueColumns: Column[] = [
  { key: 'name', label: 'Service' },
  { key: 'client_id', label: 'Company' },
  { key: 'sent', label: 'Sent', align: 'right' },
  { key: 'delivered', label: 'Delivered (paid)', align: 'right' },
  { key: 'gross_cents', label: 'Paid by people', align: 'right' },
  { key: 'company_share_cents', label: 'Company share', align: 'right' },
]
type RevenueRow = PremiumRevenue['services'][number]
</script>

<template>
  <PageHeader title="Premium SMS" description="Charged messages: people pay through their airtime, and the money is split with the company.">
    <template #actions><Button size="sm" @click="createOpen = true"><Plus /> New service</Button></template>
  </PageHeader>

  <Alert v-if="services.error.value" variant="destructive">{{ services.error.value }}</Alert>
  <DataTable v-else :columns="columns" :rows="services.data.value" :loading="services.loading.value" empty-title="No premium services yet" empty-description="Create one for a company that has a shortcode and keyword approved by the networks.">
    <template #cell-name="{ row }">
      <span class="font-medium">{{ (row as PremiumService).name }}</span>
      <div class="text-muted-foreground font-mono text-xs">{{ (row as PremiumService).keyword }} to {{ (row as PremiumService).number }}</div>
    </template>
    <template #cell-client_id="{ row }">
      <RouterLink :to="{ name: 'company', params: { id: (row as PremiumService).client_id } }" class="hover:underline">{{ companyName((row as PremiumService).client_id) }}</RouterLink>
    </template>
    <template #cell-kind="{ row }">{{ kindName((row as PremiumService).kind) }}</template>
    <template #cell-price_cents="{ row }">{{ formatKes((row as PremiumService).price_cents / 100) }}</template>
    <template #cell-company_share_bp="{ row }">{{ percent((row as PremiumService).company_share_bp) }}</template>
    <template #cell-active_subscribers="{ row }">{{ (row as PremiumService).kind === 'subscription' ? formatNumber((row as PremiumService).active_subscribers) : '—' }}</template>
    <template #cell-is_active="{ row }"><Badge :variant="(row as PremiumService).is_active ? 'success' : 'secondary'">{{ (row as PremiumService).is_active ? 'Live' : 'Paused' }}</Badge></template>
    <template #cell-actions="{ row }">
      <div class="flex justify-end gap-1">
        <Button size="sm" variant="ghost" @click="openEdit(row as PremiumService)"><Pencil /> Price</Button>
        <Button size="sm" variant="ghost" @click="toggle(row as PremiumService)">{{ (row as PremiumService).is_active ? 'Pause' : 'Resume' }}</Button>
      </div>
    </template>
  </DataTable>

  <Card class="mt-4">
    <CardHeader class="flex flex-row flex-wrap items-start justify-between gap-2">
      <div class="grid gap-1">
        <CardTitle>Revenue</CardTitle>
        <CardDescription>Only delivered messages are paid for.</CardDescription>
      </div>
      <form class="flex items-center gap-2" @submit.prevent="revenue.reload()">
        <Input v-model="month" type="month" class="w-44" aria-label="Month" />
        <Button size="sm" variant="outline" type="submit">Show</Button>
      </form>
    </CardHeader>
    <CardContent class="grid gap-4">
      <Alert v-if="revenue.error.value" variant="destructive">{{ revenue.error.value }}</Alert>
      <template v-else-if="revenue.data.value">
        <div class="grid gap-4 sm:grid-cols-3">
          <StatCard label="Paid by people" :value="formatKes(revenue.data.value.gross_cents / 100)" :footer="`${revenue.data.value.from} to ${revenue.data.value.to}`" />
          <StatCard label="Companies' share" :value="formatKes(revenue.data.value.company_share_cents / 100)" />
          <StatCard label="Stemic's share" :value="formatKes((revenue.data.value.gross_cents - revenue.data.value.company_share_cents) / 100)" footer="Before network fees" />
        </div>
        <DataTable :columns="revenueColumns" :rows="revenue.data.value.services" row-key="service_id" empty-title="No premium messages this month">
          <template #cell-client_id="{ row }">{{ companyName((row as RevenueRow).client_id) }}</template>
          <template #cell-sent="{ row }">{{ formatNumber((row as RevenueRow).sent) }}</template>
          <template #cell-delivered="{ row }">{{ formatNumber((row as RevenueRow).delivered) }}</template>
          <template #cell-gross_cents="{ row }">{{ formatKes((row as RevenueRow).gross_cents / 100) }}</template>
          <template #cell-company_share_cents="{ row }">{{ formatKes((row as RevenueRow).company_share_cents / 100) }}</template>
        </DataTable>
      </template>
    </CardContent>
  </Card>

  <Dialog v-model:open="createOpen" title="New premium service" description="The shortcode and keyword must already be approved for premium billing by the networks.">
    <form id="premium-form" class="grid gap-4" @submit.prevent="create">
      <FormField label="Company" for="pr-client" required><NativeSelect id="pr-client" v-model="form.clientId" :options="companyOptions" placeholder="Choose the company" /></FormField>
      <FormField label="Name" for="pr-name" required hint="e.g. Daily Bible verse"><Input id="pr-name" v-model="form.name" required maxlength="100" /></FormField>
      <div class="grid grid-cols-2 gap-3">
        <FormField label="Shortcode" for="pr-number" required><Input id="pr-number" v-model="form.number" required inputmode="numeric" placeholder="22555" class="font-mono" /></FormField>
        <FormField label="Keyword" for="pr-keyword" required><Input id="pr-keyword" v-model="form.keyword" required maxlength="20" class="font-mono uppercase" placeholder="VERSE" /></FormField>
      </div>
      <FormField label="Kind" for="pr-kind" hint="Subscription: people join with the keyword and are charged per message sent to them. On demand: one charged reply per request.">
        <NativeSelect id="pr-kind" v-model="form.kind" :options="[{ value: 'subscription', label: 'Subscription' }, { value: 'on_demand', label: 'On demand' }]" />
      </FormField>
      <div class="grid grid-cols-2 gap-3">
        <FormField label="Price per message (KES)" for="pr-price" required><Input id="pr-price" v-model="form.priceKes" type="number" min="0.01" step="0.01" required /></FormField>
        <FormField label="Company share (%)" for="pr-share" required><Input id="pr-share" v-model="form.share" type="number" min="0" max="100" step="0.5" required /></FormField>
      </div>
    </form>
    <template #footer>
      <Button variant="outline" @click="createOpen = false">Cancel</Button>
      <Button type="submit" form="premium-form" :disabled="!form.clientId">Create</Button>
    </template>
  </Dialog>

  <Dialog :open="!!editing" :title="`Price for ${editing?.name ?? ''}`" description="Applies to messages sent from now on." @update:open="(v) => !v && (editing = null)">
    <form id="premium-edit" class="grid grid-cols-2 gap-3" @submit.prevent="saveEdit">
      <FormField label="Price per message (KES)" for="pe-price"><Input id="pe-price" v-model="edit.priceKes" type="number" min="0.01" step="0.01" required /></FormField>
      <FormField label="Company share (%)" for="pe-share"><Input id="pe-share" v-model="edit.share" type="number" min="0" max="100" step="0.5" required /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="editing = null">Cancel</Button>
      <Button type="submit" form="premium-edit">Save</Button>
    </template>
  </Dialog>
</template>
