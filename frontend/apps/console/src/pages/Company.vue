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
  Dialog,
  formatDate,
  formatKes,
  formatNumber,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  Skeleton,
  StatCard,
  toast,
  type Column,
} from '@stemic/ui'
import { ArrowLeft, Ban, Copy, Plus, RotateCcw, ScrollText, UserPlus } from 'lucide-vue-next'
import { computed, reactive, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { CompanyDetail, CompanyUser, Transaction } from '../types'

/** One company: balances, usage, credits, settings, billing, prices and team. */
const route = useRoute()
const router = useRouter()
const session = useStaffSession()
const id = computed(() => String(route.params.id))
const company = useResource(() => api.get<CompanyDetail>(`/admin/clients/${id.value}`), null as CompanyDetail | null)
const users = useResource(() => api.get<CompanyUser[]>(`/admin/clients/${id.value}/users`), [] as CompanyUser[])
function reload() {
  void company.reload()
  void users.reload()
}
watch(id, reload)

const channelName = (c: string) => (c === 'sms' ? 'SMS' : c === 'email' ? 'Email' : c === 'whatsapp' ? 'WhatsApp' : c)
const kindName: Record<string, string> = { topup: 'Top-up', debit: 'Sent', refund: 'Refund', adjustment: 'Adjustment', bonus: 'Bonus' }

// ---- Suspend / reactivate ----
async function setActive(active: boolean) {
  const c = company.data.value
  if (!c) return
  if (
    !active &&
    !(await confirm({
      title: `Suspend ${c.name}?`,
      description: 'Their people and API keys stop working straight away. Queued messages stay queued. You can reactivate them at any time.',
      confirmLabel: 'Suspend',
      destructive: true,
    }))
  )
    return
  if (await run(() => api.patch(`/admin/clients/${id.value}`, { is_active: active }), active ? 'Reactivated' : 'Suspended')) reload()
}

// ---- Add credits (a payment received outside the portal) ----
const topUpOpen = ref(false)
const topUp = reactive({ channel: 'sms', credits: '', amountKes: '', reference: '' })
const channelOptions = [
  { value: 'sms', label: 'SMS' },
  { value: 'email', label: 'Email' },
  { value: 'whatsapp', label: 'WhatsApp' },
]
async function addCredits() {
  const credits = Number(topUp.credits)
  const kes = Number(topUp.amountKes)
  if (!Number.isInteger(credits) || credits < 1) return toast.error('Credits must be a whole number above 0.')
  if (!(kes >= 0)) return toast.error('Enter the amount paid in KES (0 for free credits).')
  const done = await run(
    () =>
      api.post<{ new_balance: number }>(`/admin/clients/${id.value}/topups`, {
        channel: topUp.channel,
        credits,
        amount_paid_cents: Math.round(kes * 100),
        payment_reference: text(topUp.reference),
      }),
    (r) => `${formatNumber(credits)} credits added. New balance ${formatNumber(r.new_balance)}.`,
  )
  if (done) {
    topUpOpen.value = false
    Object.assign(topUp, { channel: 'sms', credits: '', amountKes: '', reference: '' })
    reload()
  }
}

// ---- Settings ----
const settings = reactive({ senderId: '', sendRate: '' })
const billing = reactive({ mode: 'prepaid', smsLimit: '0', emailLimit: '0', terms: '14' })
const prices = reactive({ sms: '', email: '' })
watch(
  () => company.data.value,
  (c) => {
    if (!c) return
    settings.senderId = c.sender_id ?? ''
    settings.sendRate = c.send_rate_per_second?.toString() ?? ''
    Object.assign(billing, { mode: c.billing_mode, smsLimit: String(c.sms_credit_limit), emailLimit: String(c.email_credit_limit), terms: String(c.payment_terms_days) })
    prices.sms = c.sms_price_cents?.toString() ?? ''
    prices.email = c.email_price_cents?.toString() ?? ''
  },
)
async function saveSettings() {
  const body: Record<string, unknown> = {}
  if (text(settings.senderId)) body.sender_id = text(settings.senderId)
  if (text(settings.sendRate)) body.send_rate_per_second = Number(settings.sendRate)
  if (!Object.keys(body).length) return toast.error('Nothing to save.')
  if (await run(() => api.patch(`/admin/clients/${id.value}`, body), 'Saved')) reload()
}
async function saveBilling() {
  const body = {
    mode: billing.mode,
    sms_credit_limit: billing.mode === 'postpaid' ? Number(billing.smsLimit) : 0,
    email_credit_limit: billing.mode === 'postpaid' ? Number(billing.emailLimit) : 0,
    payment_terms_days: Number(billing.terms),
  }
  if (await run(() => api.put(`/admin/clients/${id.value}/billing`, body), 'Billing saved')) reload()
}
async function savePrices() {
  const cents = (v: unknown) => (text(v) ? Number(v) : null)
  if (await run(() => api.put(`/admin/clients/${id.value}/prices`, { sms_price_cents: cents(prices.sms), email_price_cents: cents(prices.email) }), 'Prices saved')) reload()
}

// ---- Team ----
const userOpen = ref(false)
const newUser = reactive({ name: '', email: '', role: 'admin' })
const created = ref<{ email: string; temporary_password: string } | null>(null)
const roleOptions = [
  { value: 'admin', label: 'Admin' },
  { value: 'developer', label: 'Developer' },
  { value: 'billing', label: 'Billing' },
  { value: 'sender', label: 'Sender' },
  { value: 'viewer', label: 'Viewer' },
]
async function addUser() {
  const result = await run(() =>
    api.post<{ email: string; temporary_password: string }>(`/admin/clients/${id.value}/users`, {
      name: text(newUser.name),
      email: text(newUser.email),
      role: newUser.role,
    }),
  )
  if (result) {
    created.value = result
    void users.reload()
  }
}
function closeUser() {
  userOpen.value = false
  created.value = null
  Object.assign(newUser, { name: '', email: '', role: 'admin' })
}
async function copy(text: string) {
  await navigator.clipboard.writeText(text)
  toast.success('Copied')
}

const userColumns: Column[] = [
  { key: 'name', label: 'Name' },
  { key: 'email', label: 'Email' },
  { key: 'role', label: 'Role' },
  { key: 'is_active', label: 'Status' },
  { key: 'created_at', label: 'Added' },
]
const txColumns: Column[] = [
  { key: 'created_at', label: 'Date' },
  { key: 'kind', label: 'Type' },
  { key: 'channel', label: 'Channel' },
  { key: 'amount', label: 'Credits', align: 'right' },
  { key: 'balance_after', label: 'Balance', align: 'right' },
  { key: 'amount_paid_cents', label: 'Paid', align: 'right' },
  { key: 'reference', label: 'Reference' },
]
/** Number boxes hand back numbers, text boxes strings: compare as trimmed text. */
const text = (v: unknown) => String(v ?? '').trim()
const usageOf = (channel: string) => company.data.value?.usage_30d.find((u) => u.channel === channel)
</script>

<template>
  <Alert v-if="company.error.value" variant="destructive">{{ company.error.value }}</Alert>
  <div v-else-if="!company.data.value" class="grid gap-4"><Skeleton class="h-10 w-64" /><Skeleton class="h-36 rounded-xl" /></div>
  <template v-else>
    <PageHeader :title="company.data.value.name" :description="`${company.data.value.account_number} · ${company.data.value.contact_email} · customer since ${formatDate(company.data.value.created_at)}`">
      <template #actions>
        <Button size="sm" variant="ghost" @click="router.push({ name: 'companies' })"><ArrowLeft /> Companies</Button>
        <Badge :variant="company.data.value.is_active ? 'success' : 'destructive'">{{ company.data.value.is_active ? 'Active' : 'Suspended' }}</Badge>
        <Button v-if="session.isSenior" size="sm" variant="ghost" @click="router.push({ name: 'audit', query: { client: id } })"><ScrollText /> History</Button>
        <Button size="sm" variant="outline" @click="topUpOpen = true"><Plus /> Add credits</Button>
        <Button v-if="company.data.value.is_active" size="sm" variant="outline" class="text-destructive" @click="setActive(false)"><Ban /> Suspend</Button>
        <Button v-else size="sm" @click="setActive(true)"><RotateCcw /> Reactivate</Button>
      </template>
    </PageHeader>

    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard label="SMS credits" :value="formatNumber(company.data.value.sms_credits)" :footer="`${formatNumber(usageOf('sms')?.messages ?? 0)} sent in 30 days`" :hint="usageOf('sms')?.failed ? `${formatNumber(usageOf('sms')!.failed)} failed` : undefined" />
      <StatCard label="Email credits" :value="formatNumber(company.data.value.email_credits)" :footer="`${formatNumber(usageOf('email')?.messages ?? 0)} sent in 30 days`" />
      <StatCard label="WhatsApp credits" :value="formatNumber(company.data.value.whatsapp_credits)" :footer="`${formatNumber(usageOf('whatsapp')?.messages ?? 0)} sent in 30 days`" />
      <StatCard label="Paid (30 days)" :value="formatKes(company.data.value.paid_30d_cents / 100)" :footer="company.data.value.billing_mode === 'postpaid' ? 'Postpaid: invoiced monthly' : 'Prepaid'" />
    </div>

    <div class="mt-4 grid gap-4 xl:grid-cols-3">
      <Card>
        <CardHeader>
          <CardTitle>Sending</CardTitle>
          <CardDescription>Default sender ID and how fast their sends go out.</CardDescription>
        </CardHeader>
        <CardContent>
          <form class="grid gap-4" @submit.prevent="saveSettings">
            <FormField label="Default sender ID" for="s-sender" hint="Up to 11 letters or digits. Must be approved by the networks.">
              <Input id="s-sender" v-model="settings.senderId" maxlength="11" placeholder="Platform default" />
            </FormField>
            <FormField label="Send rate (messages a second)" for="s-rate" hint="Empty: the platform default. Lower it for a company that floods the queue.">
              <Input id="s-rate" v-model="settings.sendRate" type="number" min="1" step="1" placeholder="Platform default" />
            </FormField>
            <div><Button type="submit" size="sm">Save</Button></div>
          </form>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Billing</CardTitle>
          <CardDescription>Prepaid buys credits first. Postpaid sends on credit and gets a monthly invoice.</CardDescription>
        </CardHeader>
        <CardContent>
          <form class="grid gap-4" @submit.prevent="saveBilling">
            <FormField label="Billing" for="b-mode">
              <NativeSelect id="b-mode" v-model="billing.mode" :options="[{ value: 'prepaid', label: 'Prepaid' }, { value: 'postpaid', label: 'Postpaid (invoice)' }]" />
            </FormField>
            <template v-if="billing.mode === 'postpaid'">
              <div class="grid grid-cols-2 gap-3">
                <FormField label="SMS credit limit" for="b-sms"><Input id="b-sms" v-model="billing.smsLimit" type="number" min="0" step="1" /></FormField>
                <FormField label="Email credit limit" for="b-email"><Input id="b-email" v-model="billing.emailLimit" type="number" min="0" step="1" /></FormField>
              </div>
              <FormField label="Payment terms (days)" for="b-terms"><Input id="b-terms" v-model="billing.terms" type="number" min="0" max="90" step="1" /></FormField>
            </template>
            <div><Button type="submit" size="sm" :disabled="!session.isSenior">Save billing</Button></div>
          </form>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Negotiated prices</CardTitle>
          <CardDescription>In cents per credit (80 = KES 0.80). Empty: the price list applies.</CardDescription>
        </CardHeader>
        <CardContent>
          <form class="grid gap-4" @submit.prevent="savePrices">
            <div class="grid grid-cols-2 gap-3">
              <FormField label="SMS" for="p-sms"><Input id="p-sms" v-model="prices.sms" type="number" min="1" step="1" placeholder="Price list" /></FormField>
              <FormField label="Email" for="p-email"><Input id="p-email" v-model="prices.email" type="number" min="1" step="1" placeholder="Price list" /></FormField>
            </div>
            <div><Button type="submit" size="sm" :disabled="!session.isSenior">Save prices</Button></div>
          </form>
        </CardContent>
      </Card>
    </div>

    <Card class="mt-4">
      <CardHeader class="flex flex-row items-center justify-between gap-2">
        <div class="grid gap-1">
          <CardTitle>Team</CardTitle>
          <CardDescription>People who can sign in to {{ company.data.value.name }}'s portal.</CardDescription>
        </div>
        <Button size="sm" variant="outline" @click="userOpen = true"><UserPlus /> Add person</Button>
      </CardHeader>
      <CardContent>
        <DataTable :columns="userColumns" :rows="users.data.value" :loading="users.loading.value" empty-title="No people yet">
          <template #cell-role="{ row }"><Badge variant="secondary" class="capitalize">{{ (row as CompanyUser).role }}</Badge></template>
          <template #cell-is_active="{ row }"><Badge :variant="(row as CompanyUser).is_active ? 'success' : 'secondary'">{{ (row as CompanyUser).is_active ? 'Active' : 'Deactivated' }}</Badge></template>
          <template #cell-created_at="{ row }">{{ formatDate((row as CompanyUser).created_at) }}</template>
        </DataTable>
      </CardContent>
    </Card>

    <Card class="mt-4">
      <CardHeader>
        <CardTitle>Recent credit activity</CardTitle>
        <CardDescription>The last 25 changes to their balances.</CardDescription>
      </CardHeader>
      <CardContent>
        <DataTable :columns="txColumns" :rows="company.data.value.recent_transactions" empty-title="No credit activity yet">
          <template #cell-created_at="{ row }">{{ formatDate((row as Transaction).created_at) }}</template>
          <template #cell-kind="{ row }"><Badge variant="secondary">{{ kindName[(row as Transaction).kind] ?? (row as Transaction).kind }}</Badge></template>
          <template #cell-channel="{ row }">{{ channelName((row as Transaction).channel) }}</template>
          <template #cell-amount="{ row }">
            <span :class="(row as Transaction).amount > 0 ? 'text-success' : ''">{{ (row as Transaction).amount > 0 ? '+' : '' }}{{ formatNumber((row as Transaction).amount) }}</span>
          </template>
          <template #cell-balance_after="{ row }">{{ formatNumber((row as Transaction).balance_after) }}</template>
          <template #cell-amount_paid_cents="{ row }">{{ (row as Transaction).amount_paid_cents != null ? formatKes((row as Transaction).amount_paid_cents! / 100) : '—' }}</template>
          <template #cell-reference="{ row }"><span class="text-muted-foreground font-mono text-xs">{{ (row as Transaction).reference ?? '' }}</span></template>
        </DataTable>
      </CardContent>
    </Card>
  </template>

  <Dialog v-model:open="topUpOpen" title="Add credits" description="For a payment received outside the portal (bank transfer, cheque), or free credits. It's logged with your name.">
    <form id="topup-form" class="grid gap-4" @submit.prevent="addCredits">
      <div class="grid grid-cols-2 gap-3">
        <FormField label="Credits for" for="t-channel"><NativeSelect id="t-channel" v-model="topUp.channel" :options="channelOptions" /></FormField>
        <FormField label="Credits" for="t-credits"><Input id="t-credits" v-model="topUp.credits" type="number" min="1" step="1" required /></FormField>
      </div>
      <FormField label="Amount paid (KES)" for="t-kes" hint="0 for free credits."><Input id="t-kes" v-model="topUp.amountKes" type="number" min="0" step="0.01" required /></FormField>
      <FormField label="Payment reference" for="t-ref" hint="The bank or receipt reference, so it can't be recorded twice.">
        <Input id="t-ref" v-model="topUp.reference" required maxlength="100" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="topUpOpen = false">Cancel</Button>
      <Button type="submit" form="topup-form">Add credits</Button>
    </template>
  </Dialog>

  <Dialog :open="userOpen" :title="created ? 'Person added' : 'Add a person'" @update:open="(v) => (v ? (userOpen = true) : closeUser())">
    <div v-if="created" class="grid gap-3 text-sm">
      <p>Give <strong>{{ created.email }}</strong> this temporary password privately. They choose their own at first sign-in.</p>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono">
        <span class="flex-1 break-all">{{ created.temporary_password }}</span>
        <Button size="icon-sm" variant="ghost" aria-label="Copy password" @click="copy(created.temporary_password)"><Copy /></Button>
      </div>
      <p class="text-muted-foreground">It won't be shown again.</p>
    </div>
    <form v-else id="user-form" class="grid gap-4" @submit.prevent="addUser">
      <FormField label="Name" for="u-name" required><Input id="u-name" v-model="newUser.name" required /></FormField>
      <FormField label="Email" for="u-email" required><Input id="u-email" v-model="newUser.email" type="email" required /></FormField>
      <FormField label="Role" for="u-role"><NativeSelect id="u-role" v-model="newUser.role" :options="roleOptions" /></FormField>
    </form>
    <template #footer>
      <Button v-if="created" @click="closeUser">Done</Button>
      <template v-else>
        <Button variant="outline" @click="closeUser">Cancel</Button>
        <Button type="submit" form="user-form">Add person</Button>
      </template>
    </template>
  </Dialog>
</template>
