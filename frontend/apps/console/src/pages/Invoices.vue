<script setup lang="ts">
import {
  Alert,
  Badge,
  Button,
  DataTable,
  Dialog,
  formatDate,
  formatKes,
  formatNumber,
  FormField,
  Input,
  PageHeader,
  StatCard,
  TabsList,
  TabsRoot,
  TabsTrigger,
  Textarea,
  type Column,
} from '@stemic/ui'
import { computed, reactive, ref, watch } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { Company, Invoice } from '../types'

/** Monthly invoices for postpaid companies: who owes what, and when it's due. */
const session = useStaffSession()
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const companyName = (id: string) => companies.data.value.find((c) => c.id === id)?.name ?? 'Unknown company'
const status = ref('issued')
const invoices = useResource(() => api.get<Invoice[]>('/admin/invoices', { status: status.value }), [] as Invoice[])
watch(status, () => void invoices.reload())

const owed = computed(() => invoices.data.value.reduce((sum, i) => sum + i.amount_kes, 0))
const overdue = computed(() => invoices.data.value.filter((i) => i.overdue))

// ---- Mark paid / void ----
const action = ref<{ kind: 'paid' | 'void'; invoice: Invoice } | null>(null)
const form = reactive({ reference: '', note: '' })
function open(kind: 'paid' | 'void', invoice: Invoice) {
  Object.assign(form, { reference: '', note: '' })
  action.value = { kind, invoice }
}
async function submit() {
  const a = action.value
  if (!a) return
  const ok =
    a.kind === 'paid'
      ? await run(() => api.post(`/admin/invoices/${a.invoice.id}/mark-paid`, { reference: form.reference.trim(), note: form.note.trim() || undefined }), 'Marked paid')
      : await run(() => api.post(`/admin/invoices/${a.invoice.id}/void`, { note: form.note.trim() }), 'Voided')
  if (ok) {
    action.value = null
    void invoices.reload()
  }
}

const columns: Column[] = [
  { key: 'number', label: 'Invoice' },
  { key: 'client_id', label: 'Company' },
  { key: 'period', label: 'Period' },
  { key: 'usage', label: 'Used' },
  { key: 'amount_kes', label: 'Amount', align: 'right' },
  { key: 'due_at', label: 'Due' },
  { key: 'paid', label: 'Paid' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="Invoices" description="Postpaid companies are invoiced at the start of each month for what they sent." />

  <TabsRoot v-model="status">
    <TabsList class="mb-4">
      <TabsTrigger value="issued">Unpaid</TabsTrigger>
      <TabsTrigger value="paid">Paid</TabsTrigger>
      <TabsTrigger value="void">Void</TabsTrigger>
    </TabsList>
  </TabsRoot>

  <div v-if="status === 'issued' && invoices.data.value.length" class="mb-4 grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
    <StatCard label="Owed" :value="formatKes(owed)" :footer="`${formatNumber(invoices.data.value.length)} unpaid ${invoices.data.value.length === 1 ? 'invoice' : 'invoices'}`" />
    <StatCard label="Overdue" :value="formatKes(overdue.reduce((s, i) => s + i.amount_kes, 0))" :footer="`${formatNumber(overdue.length)} past their due date`" />
  </div>

  <Alert v-if="invoices.error.value" variant="destructive">{{ invoices.error.value }}</Alert>
  <DataTable v-else :columns="columns" :rows="invoices.data.value" :loading="invoices.loading.value" :empty-title="status === 'issued' ? 'Nothing owed' : 'No invoices here'">
    <template #cell-number="{ row }"><span class="font-mono text-xs">{{ (row as Invoice).number }}</span></template>
    <template #cell-client_id="{ row }">
      <RouterLink :to="{ name: 'company', params: { id: (row as Invoice).client_id } }" class="font-medium hover:underline">{{ companyName((row as Invoice).client_id) }}</RouterLink>
    </template>
    <template #cell-period="{ row }">{{ (row as Invoice).period_start }} to {{ (row as Invoice).period_end }}</template>
    <template #cell-usage="{ row }">
      <span class="text-xs">
        <template v-if="(row as Invoice).sms_credits">{{ formatNumber((row as Invoice).sms_credits) }} SMS</template>
        <template v-if="(row as Invoice).sms_credits && (row as Invoice).email_credits"> · </template>
        <template v-if="(row as Invoice).email_credits">{{ formatNumber((row as Invoice).email_credits) }} email</template>
      </span>
    </template>
    <template #cell-amount_kes="{ row }"><span class="font-medium">{{ formatKes((row as Invoice).amount_kes) }}</span></template>
    <template #cell-due_at="{ row }">
      {{ formatDate((row as Invoice).due_at) }}
      <Badge v-if="(row as Invoice).overdue" variant="destructive" class="ml-1">Overdue</Badge>
    </template>
    <template #cell-paid="{ row }">
      <span v-if="(row as Invoice).paid_at" class="text-xs">{{ formatDate((row as Invoice).paid_at!) }} · <span class="font-mono">{{ (row as Invoice).payment_reference }}</span></span>
      <span v-else class="text-muted-foreground">—</span>
    </template>
    <template #cell-actions="{ row }">
      <div v-if="(row as Invoice).status === 'issued'" class="flex justify-end gap-1">
        <Button size="sm" variant="outline" @click="open('paid', row as Invoice)">Mark paid</Button>
        <Button v-if="session.isSenior" size="sm" variant="ghost" class="text-destructive" @click="open('void', row as Invoice)">Void</Button>
      </div>
    </template>
  </DataTable>

  <Dialog :open="!!action" :title="action?.kind === 'paid' ? `Mark ${action.invoice.number} paid` : `Void ${action?.invoice.number ?? ''}`" @update:open="(v) => !v && (action = null)">
    <form id="invoice-form" class="grid gap-4" @submit.prevent="submit">
      <p v-if="action" class="text-sm">{{ companyName(action.invoice.client_id) }}: {{ formatKes(action.invoice.amount_kes) }}, due {{ formatDate(action.invoice.due_at) }}.</p>
      <FormField v-if="action?.kind === 'paid'" label="Payment reference" for="inv-ref" required hint="The bank, M-Pesa or cheque reference.">
        <Input id="inv-ref" v-model="form.reference" required maxlength="100" />
      </FormField>
      <p v-if="action?.kind === 'void'" class="text-muted-foreground text-sm">Voiding cancels the invoice without payment, for example when it was issued by mistake. It can't be undone.</p>
      <FormField :label="action?.kind === 'void' ? 'Why' : 'Note (optional)'" for="inv-note" :required="action?.kind === 'void'">
        <Textarea id="inv-note" v-model="form.note" rows="2" maxlength="500" :required="action?.kind === 'void'" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="action = null">Cancel</Button>
      <Button type="submit" form="invoice-form" :variant="action?.kind === 'void' ? 'destructive' : 'default'">{{ action?.kind === 'paid' ? 'Mark paid' : 'Void invoice' }}</Button>
    </template>
  </Dialog>
</template>
