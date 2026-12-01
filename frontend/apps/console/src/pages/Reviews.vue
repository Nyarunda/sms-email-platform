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
  NativeSelect,
  PageHeader,
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
  Textarea,
  type Column,
} from '@stemic/ui'
import { Check, Download, X } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import { useStaffSession } from '../stores/session'
import type { CardPayment, Company, PaybillPayment, PaymentReview, SenderIdApplication } from '../types'

/**
 * Everything waiting for a person: M-Pesa payments the system couldn't settle,
 * sender ID applications, Paybill payments nobody could match, and card
 * payments to check. Money needs two people: one proposes, another approves.
 */
const session = useStaffSession()
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const companyName = (id: string | null) => (id ? (companies.data.value.find((c) => c.id === id)?.name ?? 'Unknown company') : '—')
const companyOptions = computed(() => companies.data.value.map((c) => ({ value: c.id, label: `${c.name} (${c.contact_email})` })))
const channelName = (c: string | null) => (c === 'sms' ? 'SMS' : c === 'email' ? 'Email' : c === 'whatsapp' ? 'WhatsApp' : (c ?? '—'))
const byMe = (staffId: string | null) => !!staffId && staffId === session.me?.id

const mpesa = useResource(() => api.get<PaymentReview[]>('/admin/payments/review', { limit: 200 }), [] as PaymentReview[])
const senders = useResource(() => api.get<SenderIdApplication[]>('/admin/sender-ids', { status: 'submitted', limit: 200 }), [] as SenderIdApplication[])
const paybill = useResource(() => api.get<PaybillPayment[]>('/admin/paybill', { status: 'unmatched' }), [] as PaybillPayment[])
const cards = useResource(() => api.get<CardPayment[]>('/admin/card-payments', { status: 'needs_review' }), [] as CardPayment[])

// ---- One dialog for every decision that needs a note ----
type Action =
  | { kind: 'mpesa-paid' | 'mpesa-failed' | 'mpesa-approve'; payment: PaymentReview }
  | { kind: 'sender'; app: SenderIdApplication; network: string; decision: 'approved' | 'rejected' }
  | { kind: 'paybill-assign' | 'paybill-approve' | 'paybill-returned'; payment: PaybillPayment }
const action = ref<Action | null>(null)
const form = reactive({ note: '', receipt: '', reference: '', expires: '', clientId: '', channel: 'sms' })
function open(a: Action) {
  Object.assign(form, { note: '', receipt: '', reference: '', expires: '', clientId: '', channel: 'sms' })
  action.value = a
}
const busy = ref(false)
const title = computed(() => {
  const a = action.value
  if (!a) return ''
  switch (a.kind) {
    case 'mpesa-paid':
      return 'Propose: this payment arrived'
    case 'mpesa-failed':
      return 'Mark the payment failed'
    case 'mpesa-approve':
      return 'Approve and add the credits'
    case 'sender':
      return `${a.decision === 'approved' ? 'Approve' : 'Reject'} ${a.app.name} on ${a.network}`
    case 'paybill-assign':
      return 'Credit this payment to a company'
    case 'paybill-approve':
      return 'Approve and add the credits'
    case 'paybill-returned':
      return 'Mark the money returned'
  }
  return ''
})

async function submit() {
  const a = action.value
  if (!a) return
  const note = form.note.trim()
  busy.value = true
  let ok: unknown
  switch (a.kind) {
    case 'mpesa-paid':
      ok = await run(() => api.post(`/admin/payments/${a.payment.id}/resolve`, { outcome: 'paid', receipt_number: form.receipt.trim(), note }), 'Proposed. A different staff member must approve it.')
      break
    case 'mpesa-failed':
      ok = await run(() => api.post(`/admin/payments/${a.payment.id}/resolve`, { outcome: 'failed', note }), 'Marked failed')
      break
    case 'mpesa-approve':
      ok = await run(() => api.post(`/admin/payments/${a.payment.id}/approve`, { note }), 'Approved: credits added')
      break
    case 'sender': {
      const body: Record<string, string> = { decision: a.decision }
      if (note) body.note = note
      if (form.reference.trim()) body.reference = form.reference.trim()
      if (form.expires) body.expires_at = new Date(`${form.expires}T23:59:59`).toISOString()
      ok = await run(() => api.post(`/admin/sender-ids/${a.app.id}/networks/${encodeURIComponent(a.network)}`, body), a.decision === 'approved' ? 'Approved' : 'Rejected')
      break
    }
    case 'paybill-assign':
      if (!form.clientId) {
        busy.value = false
        return
      }
      ok = await run(
        () => api.post<{ credited: boolean }>(`/admin/paybill/${a.payment.id}/assign`, { client_id: form.clientId, channel: form.channel, note }),
        (r) => (r.credited ? 'Credited' : 'Proposed. A different staff member must approve it.'),
      )
      break
    case 'paybill-approve':
      ok = await run(() => api.post(`/admin/paybill/${a.payment.id}/approve`, { note }), 'Approved: credits added')
      break
    case 'paybill-returned':
      ok = await run(() => api.post(`/admin/paybill/${a.payment.id}/returned`, { note }), 'Marked returned')
      break
  }
  busy.value = false
  if (ok) {
    action.value = null
    void mpesa.reload()
    void senders.reload()
    void paybill.reload()
  }
}
const noteRequired = computed(() => action.value?.kind !== 'sender' || action.value.decision === 'rejected')

async function download(app: SenderIdApplication, docId: string, filename: string) {
  await run(() => api.download(`/admin/sender-ids/${app.id}/documents/${docId}`, filename))
}

const mpesaColumns: Column[] = [
  { key: 'created_at', label: 'Started' },
  { key: 'client_id', label: 'Company' },
  { key: 'credits', label: 'Credits', align: 'right' },
  { key: 'amount_kes', label: 'Amount', align: 'right' },
  { key: 'phone', label: 'Phone' },
  { key: 'result_desc', label: 'What M-Pesa said' },
  { key: 'actions', label: '', align: 'right' },
]
const paybillColumns: Column[] = [
  { key: 'received_at', label: 'Received' },
  { key: 'trans_id', label: 'Receipt' },
  { key: 'amount_kes', label: 'Amount', align: 'right' },
  { key: 'bill_ref', label: 'Account typed' },
  { key: 'payer_name', label: 'Payer' },
  { key: 'actions', label: '', align: 'right' },
]
const cardColumns: Column[] = [
  { key: 'created_at', label: 'Started' },
  { key: 'client_id', label: 'Company' },
  { key: 'channel', label: 'For' },
  { key: 'credits', label: 'Credits', align: 'right' },
  { key: 'amount_kes', label: 'Amount', align: 'right' },
  { key: 'result_desc', label: 'Detail' },
]
</script>

<template>
  <PageHeader title="Reviews" description="Payments and applications waiting for a person. Adding credits by hand needs two staff members." />

  <TabsRoot default-value="mpesa">
    <TabsList class="mb-4">
      <TabsTrigger value="mpesa">M-Pesa <Badge v-if="mpesa.data.value.length" variant="warning" class="ml-1">{{ mpesa.data.value.length }}</Badge></TabsTrigger>
      <TabsTrigger value="senders">Sender IDs <Badge v-if="senders.data.value.length" variant="warning" class="ml-1">{{ senders.data.value.length }}</Badge></TabsTrigger>
      <TabsTrigger value="paybill">Paybill <Badge v-if="paybill.data.value.length" variant="warning" class="ml-1">{{ paybill.data.value.length }}</Badge></TabsTrigger>
      <TabsTrigger value="cards">Card <Badge v-if="cards.data.value.length" variant="warning" class="ml-1">{{ cards.data.value.length }}</Badge></TabsTrigger>
    </TabsList>

    <TabsContent value="mpesa">
      <p class="text-muted-foreground mb-3 text-sm">STK payments the system couldn't settle by itself. Check the M-Pesa statement, then propose "arrived" with the receipt number. Someone else approves.</p>
      <Alert v-if="mpesa.error.value" variant="destructive">{{ mpesa.error.value }}</Alert>
      <DataTable :columns="mpesaColumns" :rows="mpesa.data.value" :loading="mpesa.loading.value" empty-title="Nothing to check" empty-description="Every M-Pesa payment has settled.">
        <template #cell-created_at="{ row }">{{ formatDate((row as PaymentReview).created_at) }}</template>
        <template #cell-client_id="{ row }">
          <RouterLink :to="{ name: 'company', params: { id: (row as PaymentReview).client_id } }" class="font-medium hover:underline">{{ companyName((row as PaymentReview).client_id) }}</RouterLink>
          <div class="text-muted-foreground text-xs">{{ channelName((row as PaymentReview).channel) }}</div>
        </template>
        <template #cell-credits="{ row }">{{ formatNumber((row as PaymentReview).credits) }}</template>
        <template #cell-amount_kes="{ row }">{{ formatKes((row as PaymentReview).amount_kes) }}</template>
        <template #cell-result_desc="{ row }">
          <span class="text-muted-foreground text-xs">{{ (row as PaymentReview).result_desc ?? '—' }}</span>
          <div v-if="(row as PaymentReview).review_proposed_receipt" class="mt-1 text-xs">
            <Badge variant="warning">Proposed paid</Badge> {{ (row as PaymentReview).review_proposed_receipt }}{{ byMe((row as PaymentReview).review_proposed_by) ? ' (by you)' : '' }}
          </div>
        </template>
        <template #cell-actions="{ row }">
          <div class="flex justify-end gap-1">
            <template v-if="(row as PaymentReview).review_proposed_receipt">
              <Button size="sm" :disabled="byMe((row as PaymentReview).review_proposed_by)" :title="byMe((row as PaymentReview).review_proposed_by) ? 'Someone else must approve your proposal' : undefined" @click="open({ kind: 'mpesa-approve', payment: row as PaymentReview })"><Check /> Approve</Button>
            </template>
            <Button v-else size="sm" variant="outline" @click="open({ kind: 'mpesa-paid', payment: row as PaymentReview })"><Check /> Arrived</Button>
            <Button size="sm" variant="ghost" class="text-destructive" @click="open({ kind: 'mpesa-failed', payment: row as PaymentReview })"><X /> Failed</Button>
          </div>
        </template>
      </DataTable>
    </TabsContent>

    <TabsContent value="senders">
      <Alert v-if="senders.error.value" variant="destructive">{{ senders.error.value }}</Alert>
      <div v-if="!senders.loading.value && !senders.data.value.length" class="text-muted-foreground rounded-xl border p-8 text-center text-sm">No sender ID applications waiting.</div>
      <div class="grid gap-4">
        <div v-for="app in senders.data.value" :key="app.id" class="bg-card rounded-xl border p-4">
          <div class="flex flex-wrap items-start justify-between gap-2">
            <div>
              <p class="text-base font-semibold">{{ app.name }}</p>
              <p class="text-muted-foreground text-sm">
                <RouterLink :to="{ name: 'company', params: { id: app.client_id } }" class="hover:underline">{{ companyName(app.client_id) }}</RouterLink>
                · submitted {{ app.submitted_at ? formatDate(app.submitted_at) : '—' }}
              </p>
            </div>
            <Badge :variant="statusVariant(app.status)">{{ app.status }}</Badge>
          </div>
          <dl class="mt-3 grid gap-x-6 gap-y-2 text-sm sm:grid-cols-[9rem_1fr]">
            <dt class="text-muted-foreground">Purpose</dt>
            <dd>{{ app.purpose }}</dd>
            <template v-if="app.sample_message">
              <dt class="text-muted-foreground">Sample message</dt>
              <dd class="bg-muted/40 rounded-md border p-2 whitespace-pre-wrap">{{ app.sample_message }}</dd>
            </template>
            <dt class="text-muted-foreground">Documents</dt>
            <dd class="flex flex-wrap gap-2">
              <span v-if="!app.documents.length" class="text-muted-foreground">None uploaded</span>
              <Button v-for="d in app.documents" :key="d.id" size="xs" variant="outline" @click="download(app, d.id, d.filename)"><Download /> {{ d.kind }}: {{ d.filename }}</Button>
            </dd>
          </dl>
          <div class="mt-3 grid gap-2">
            <div v-for="n in app.networks" :key="n.network" class="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-sm">
              <span class="flex items-center gap-2 font-medium capitalize">{{ n.network }} <Badge :variant="statusVariant(n.status)">{{ n.status }}</Badge></span>
              <div class="flex gap-1">
                <Button size="sm" variant="outline" @click="open({ kind: 'sender', app, network: n.network, decision: 'approved' })"><Check /> Approve</Button>
                <Button size="sm" variant="ghost" class="text-destructive" @click="open({ kind: 'sender', app, network: n.network, decision: 'rejected' })"><X /> Reject</Button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </TabsContent>

    <TabsContent value="paybill">
      <p class="text-muted-foreground mb-3 text-sm">Paybill payments whose account number didn't match a company. Find who paid, then credit them, or mark the money returned.</p>
      <Alert v-if="paybill.error.value" variant="destructive">{{ paybill.error.value }}</Alert>
      <DataTable :columns="paybillColumns" :rows="paybill.data.value" :loading="paybill.loading.value" empty-title="Nothing unmatched">
        <template #cell-received_at="{ row }">{{ formatDate((row as PaybillPayment).received_at) }}</template>
        <template #cell-trans_id="{ row }"><span class="font-mono text-xs">{{ (row as PaybillPayment).trans_id }}</span></template>
        <template #cell-amount_kes="{ row }">{{ formatKes((row as PaybillPayment).amount_kes) }}</template>
        <template #cell-bill_ref="{ row }">
          <span class="font-mono text-xs">{{ (row as PaybillPayment).bill_ref || '(empty)' }}</span>
          <div v-if="(row as PaybillPayment).proposed_client_id" class="mt-1 text-xs">
            <Badge variant="warning">Proposed</Badge> {{ companyName((row as PaybillPayment).proposed_client_id) }}, {{ channelName((row as PaybillPayment).proposed_channel) }}{{ byMe((row as PaybillPayment).proposed_by) ? ' (by you)' : '' }}
          </div>
        </template>
        <template #cell-payer_name="{ row }">{{ (row as PaybillPayment).payer_name ?? '—' }}</template>
        <template #cell-actions="{ row }">
          <div class="flex justify-end gap-1">
            <Button v-if="(row as PaybillPayment).proposed_client_id" size="sm" :disabled="byMe((row as PaybillPayment).proposed_by)" @click="open({ kind: 'paybill-approve', payment: row as PaybillPayment })"><Check /> Approve</Button>
            <Button v-else size="sm" variant="outline" @click="open({ kind: 'paybill-assign', payment: row as PaybillPayment })">Credit a company</Button>
            <Button size="sm" variant="ghost" @click="open({ kind: 'paybill-returned', payment: row as PaybillPayment })">Returned</Button>
          </div>
        </template>
      </DataTable>
    </TabsContent>

    <TabsContent value="cards">
      <p class="text-muted-foreground mb-3 text-sm">Card payments the payment provider flagged. Check them in the provider's dashboard; the reconciler settles them when the provider decides.</p>
      <Alert v-if="cards.error.value" variant="destructive">{{ cards.error.value }}</Alert>
      <DataTable :columns="cardColumns" :rows="cards.data.value" :loading="cards.loading.value" empty-title="No card payments to check">
        <template #cell-created_at="{ row }">{{ formatDate((row as CardPayment).created_at) }}</template>
        <template #cell-client_id="{ row }">{{ companyName((row as CardPayment).client_id) }}</template>
        <template #cell-channel="{ row }">{{ channelName((row as CardPayment).channel) }}</template>
        <template #cell-credits="{ row }">{{ formatNumber((row as CardPayment).credits) }}</template>
        <template #cell-amount_kes="{ row }">{{ formatKes((row as CardPayment).amount_kes) }}</template>
        <template #cell-result_desc="{ row }"><span class="text-muted-foreground text-xs">{{ (row as CardPayment).result_desc ?? '' }}</span></template>
      </DataTable>
    </TabsContent>
  </TabsRoot>

  <Dialog :open="!!action" :title="title" @update:open="(v) => !v && (action = null)">
    <form id="review-form" class="grid gap-4" @submit.prevent="submit">
      <template v-if="action && (action.kind === 'mpesa-paid' || action.kind === 'mpesa-approve' || action.kind === 'mpesa-failed')">
        <p class="text-sm">
          {{ formatKes(action.payment.amount_kes) }} from {{ action.payment.phone }} for {{ formatNumber(action.payment.credits) }} {{ channelName(action.payment.channel) }} credits
          ({{ companyName(action.payment.client_id) }}).
        </p>
        <p v-if="action.kind === 'mpesa-approve'" class="text-sm">
          Proposed receipt <strong class="font-mono">{{ action.payment.review_proposed_receipt }}</strong>: "{{ action.payment.review_proposed_note }}". Check it in the M-Pesa statement before approving.
        </p>
        <FormField v-if="action.kind === 'mpesa-paid'" label="M-Pesa receipt number" for="r-receipt" required>
          <Input id="r-receipt" v-model="form.receipt" class="font-mono uppercase" maxlength="20" required placeholder="QJK3XXXXXX" />
        </FormField>
      </template>
      <template v-if="action?.kind === 'sender' && action.decision === 'approved'">
        <FormField label="Network's reference" for="r-ref"><Input id="r-ref" v-model="form.reference" /></FormField>
        <FormField label="Approval runs out on" for="r-exp" hint="Optional. They're warned before it expires."><Input id="r-exp" v-model="form.expires" type="date" /></FormField>
      </template>
      <template v-if="action && (action.kind === 'paybill-assign' || action.kind === 'paybill-approve' || action.kind === 'paybill-returned')">
        <p class="text-sm">
          {{ formatKes(action.payment.amount_kes) }}, receipt <span class="font-mono">{{ action.payment.trans_id }}</span>, account typed "{{ action.payment.bill_ref }}"{{ action.payment.payer_name ? `, from ${action.payment.payer_name}` : '' }}.
        </p>
        <template v-if="action.kind === 'paybill-assign'">
          <FormField label="Company" for="r-company" required><NativeSelect id="r-company" v-model="form.clientId" :options="companyOptions" placeholder="Choose the company" /></FormField>
          <FormField label="Credits for" for="r-channel"><NativeSelect id="r-channel" v-model="form.channel" :options="[{ value: 'sms', label: 'SMS' }, { value: 'email', label: 'Email' }, { value: 'whatsapp', label: 'WhatsApp' }]" /></FormField>
        </template>
      </template>
      <FormField :label="noteRequired ? 'Note: what you checked' : 'Note for the company (optional)'" for="r-note" :required="noteRequired">
        <Textarea id="r-note" v-model="form.note" rows="3" maxlength="500" :required="noteRequired" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="action = null">Cancel</Button>
      <Button type="submit" form="review-form" :loading="busy">Confirm</Button>
    </template>
  </Dialog>
</template>
