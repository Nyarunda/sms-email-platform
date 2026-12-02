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
  FormField,
  formatDate,
  formatKes,
  formatNumber,
  Input,
  NativeSelect,
  PageHeader,
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
  toast,
} from '@stemic/ui'
import { CreditCard, Landmark, Smartphone } from 'lucide-vue-next'
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import type { MpesaPayment, PaybillDetails, PriceQuote } from '../types'

const route = useRoute()
// "Buy N credits" from a refused send opens this page with ?channel=&credits=.
const asked = Number(route.query.credits)
const channel = ref(['sms', 'email', 'whatsapp'].includes(String(route.query.channel)) ? String(route.query.channel) : 'sms')
const credits = ref<string | number | null>(Number.isInteger(asked) && asked > 0 ? asked : 1000)
const phone = ref('')
const email = ref('')
const quote = ref<PriceQuote | null>(null)
const busy = ref(false)

const payments = useResource(() => api.get<MpesaPayment[]>('/v1/topups/mpesa'), [] as MpesaPayment[])
const paybill = useResource(() => api.get<PaybillDetails>('/v1/topups/paybill').catch(() => null), null as PaybillDetails | null)

let quoteTimer: ReturnType<typeof setTimeout> | undefined
watch(
  [channel, credits],
  () => {
    clearTimeout(quoteTimer)
    quote.value = null
    const amount = Number(credits.value)
    if (!amount || amount < 1) return
    quoteTimer = setTimeout(async () => {
      quote.value = await api.get<PriceQuote>('/v1/pricing/quote', { channel: channel.value, credits: amount }).catch(() => null)
    }, 300)
  },
  { immediate: true },
)

/** Below the smallest top-up: how many credits reach it at this price. */
const minimumCredits = computed(() => {
  const q = quote.value
  if (!q?.min_topup_kes || q.amount_kes >= q.min_topup_kes) return null
  return Math.ceil((q.min_topup_kes * 100) / q.price_cents_per_credit)
})

// While an M-Pesa prompt is open, check for the result every few seconds,
// and say so when the credits land.
const poll = setInterval(async () => {
  const pending = payments.data.value.filter((p) => p.status === 'pending').map((p) => p.id)
  if (!pending.length) return
  await payments.reload()
  for (const p of payments.data.value) {
    if (!pending.includes(p.id)) continue
    if (p.status === 'succeeded') toast.success(`Payment received: ${formatNumber(p.credits)} ${p.channel === 'sms' ? 'SMS' : p.channel} credits added`)
    else if (p.status === 'failed' || p.status === 'cancelled') toast.error('The M-Pesa payment did not go through')
  }
}, 4000)
onBeforeUnmount(() => {
  clearInterval(poll)
  clearTimeout(quoteTimer)
})

async function payMpesa() {
  busy.value = true
  const result = await run(
    () => api.post('/v1/topups/mpesa', { channel: channel.value, credits: Number(credits.value), phone: phone.value.trim() }, { 'Idempotency-Key': crypto.randomUUID() }),
    'Check your phone and enter your M-Pesa PIN.',
  )
  busy.value = false
  if (result) void payments.reload()
}

async function payCard() {
  busy.value = true
  const body: Record<string, unknown> = { channel: channel.value, credits: Number(credits.value) }
  if (email.value.trim()) body.email = email.value.trim()
  const result = await run(() => api.post<{ payment?: { redirect_url?: string | null } }>('/v1/topups/card', body))
  busy.value = false
  const url = result?.payment?.redirect_url
  // Only ever leave for an https payment page.
  if (url && url.startsWith('https://')) window.location.assign(url)
}

const channels = [
  { value: 'sms', label: 'SMS credits' },
  { value: 'email', label: 'Email credits' },
  { value: 'whatsapp', label: 'WhatsApp credits' },
]
</script>

<template>
  <PageHeader title="Buy credits" description="Pay by M-Pesa or card. Credits never expire." />

  <div class="grid gap-4 lg:grid-cols-3">
    <Card class="lg:col-span-2">
      <CardHeader>
        <CardTitle>How many credits?</CardTitle>
        <CardDescription>Bigger top-ups get a lower price per credit.</CardDescription>
      </CardHeader>
      <CardContent class="grid gap-5">
        <div class="grid gap-4 sm:grid-cols-2">
          <FormField label="Credits for" for="channel"><NativeSelect id="channel" v-model="channel" :options="channels" /></FormField>
          <FormField label="Credits" for="credits"><Input id="credits" v-model="credits" type="number" min="1" step="1" inputmode="numeric" /></FormField>
        </div>
        <div class="bg-muted/50 flex flex-wrap items-baseline justify-between gap-2 rounded-lg border p-4">
          <span class="text-muted-foreground text-sm">You pay</span>
          <span class="text-2xl font-semibold tabular-nums">{{ quote ? formatKes(quote.amount_kes) : '—' }}</span>
          <span v-if="quote" class="text-muted-foreground w-full text-xs">
            {{ (quote.price_cents_per_credit / 100).toFixed(2) }} KES per credit
            <Badge v-if="quote.basis !== 'default'" variant="success" class="ml-1">{{ quote.basis === 'tier' ? 'volume price' : 'your price' }}</Badge>
          </span>
        </div>
        <Alert v-if="minimumCredits && quote" variant="warning">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span>The smallest top-up is {{ formatKes(quote.min_topup_kes!) }}.</span>
            <Button size="sm" variant="outline" @click="credits = minimumCredits">Buy {{ formatNumber(minimumCredits) }} credits instead</Button>
          </div>
        </Alert>

        <TabsRoot default-value="mpesa">
          <TabsList class="mb-4">
            <TabsTrigger value="mpesa"><Smartphone /> M-Pesa</TabsTrigger>
            <TabsTrigger value="card"><CreditCard /> Card</TabsTrigger>
            <TabsTrigger v-if="paybill.data.value" value="paybill"><Landmark /> Paybill</TabsTrigger>
          </TabsList>
          <TabsContent value="mpesa">
            <form class="grid gap-4 sm:grid-cols-[1fr_auto] sm:items-end" @submit.prevent="payMpesa">
              <FormField label="M-Pesa phone number" for="phone" hint="You'll get a prompt on this phone.">
                <Input id="phone" v-model="phone" type="tel" placeholder="0712 345 678" required autocomplete="tel" />
              </FormField>
              <Button type="submit" :loading="busy" :disabled="!quote || !!minimumCredits" class="sm:mb-5">Pay {{ quote ? formatKes(quote.amount_kes) : '' }}</Button>
            </form>
          </TabsContent>
          <TabsContent value="card">
            <form class="grid gap-4 sm:grid-cols-[1fr_auto] sm:items-end" @submit.prevent="payCard">
              <FormField label="Email for the receipt" for="email" hint="You'll finish paying on PesaPal's secure page.">
                <Input id="email" v-model="email" type="email" autocomplete="email" />
              </FormField>
              <Button type="submit" :loading="busy" :disabled="!quote || !!minimumCredits" class="sm:mb-5">Continue to payment</Button>
            </form>
          </TabsContent>
          <TabsContent v-if="paybill.data.value" value="paybill">
            <div class="grid gap-3 text-sm">
              <p class="text-muted-foreground">{{ paybill.data.value.how_to_pay }}</p>
              <div class="grid gap-2 sm:grid-cols-3">
                <div class="rounded-lg border p-3"><div class="text-muted-foreground text-xs">Paybill</div><div class="text-lg font-semibold">{{ paybill.data.value.paybill }}</div></div>
                <div class="rounded-lg border p-3"><div class="text-muted-foreground text-xs">Account (SMS)</div><div class="text-lg font-semibold">{{ paybill.data.value.account_numbers.sms }}</div></div>
                <div class="rounded-lg border p-3"><div class="text-muted-foreground text-xs">Account (email)</div><div class="text-lg font-semibold">{{ paybill.data.value.account_numbers.email }}</div></div>
              </div>
            </div>
          </TabsContent>
        </TabsRoot>
      </CardContent>
    </Card>

    <div class="grid h-fit gap-4">
      <Alert>
        <Smartphone />
        <div class="col-start-2 grid gap-1">
          <span class="font-medium">Credits arrive automatically</span>
          <span class="text-muted-foreground">As soon as M-Pesa or the card network confirms the payment. If something looks stuck, it shows below and our team checks it.</span>
        </div>
      </Alert>
      <div class="bg-card rounded-xl border p-4 text-sm">
        <p class="mb-2 font-medium">How credits work</p>
        <ul class="text-muted-foreground grid list-disc gap-1.5 pl-4">
          <li>One SMS credit sends one SMS part (up to 160 characters) to one person. Longer messages use more parts.</li>
          <li>One email credit sends one email to one person.</li>
          <li>Credits are taken when a message is accepted for sending. Messages that fail to send are refunded.</li>
          <li>People who opted out, and duplicate numbers, are skipped and not charged.</li>
          <li>Credits never expire.</li>
        </ul>
      </div>
    </div>
  </div>

  <h2 class="mt-8 mb-3 text-lg font-semibold">M-Pesa payments</h2>
  <DataTable
    :columns="[
      { key: 'created_at', label: 'Date' },
      { key: 'channel', label: 'For' },
      { key: 'credits', label: 'Credits', align: 'right' },
      { key: 'amount_kes', label: 'Amount', align: 'right' },
      { key: 'status', label: 'Status' },
      { key: 'receipt_number', label: 'Receipt' },
    ]"
    :rows="payments.data.value"
    :loading="payments.loading.value"
    empty-title="No M-Pesa payments yet"
  >
    <template #cell-created_at="{ row }">{{ formatDate((row as MpesaPayment).created_at) }}</template>
    <template #cell-channel="{ row }"><span class="uppercase">{{ (row as MpesaPayment).channel }}</span></template>
    <template #cell-credits="{ row }">{{ formatNumber((row as MpesaPayment).credits) }}</template>
    <template #cell-amount_kes="{ row }">{{ formatKes((row as MpesaPayment).amount_kes) }}</template>
    <template #cell-status="{ row }">
      <Badge :variant="statusVariant((row as MpesaPayment).status)" :title="(row as MpesaPayment).result_desc ?? undefined">{{ (row as MpesaPayment).status }}</Badge>
    </template>
  </DataTable>
</template>
