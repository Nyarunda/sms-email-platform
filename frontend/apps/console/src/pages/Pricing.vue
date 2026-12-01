<script setup lang="ts">
import {
  Alert,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  formatKes,
  formatNumber,
  Input,
  PageHeader,
  Skeleton,
} from '@stemic/ui'
import { Plus, Trash2 } from 'lucide-vue-next'
import { reactive, watch } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { PriceList } from '../types'

/** Volume prices: the more credits a company buys at once, the less each costs. */
const session = useStaffSession()
const prices = useResource(() => api.get<PriceList>('/admin/pricing'), null as PriceList | null)
const channels = [
  { key: 'sms', label: 'SMS', unit: 'per SMS part (160 characters)' },
  { key: 'email', label: 'Email', unit: 'per email' },
  { key: 'whatsapp', label: 'WhatsApp', unit: 'per conversation credit' },
]

/** Editable copies, as text so empty boxes stay empty. */
const drafts = reactive<Record<string, { min: string; price: string }[]>>({})
watch(
  () => prices.data.value,
  (list) => {
    if (!list) return
    for (const c of channels) {
      drafts[c.key] = (list[c.key]?.tiers ?? []).map((t) => ({ min: String(t.min_credits), price: String(t.price_cents) }))
    }
  },
)

const kes = (cents: number) => `KES ${(cents / 100).toFixed(2)}`
/** What a few typical top-ups cost with the tiers as typed. */
function examples(channel: string) {
  const def = prices.data.value?.[channel]?.default_price_cents ?? 0
  const tiers = (drafts[channel] ?? [])
    .map((t) => ({ min: Number(t.min), price: Number(t.price) }))
    .filter((t) => t.min > 0 && t.price > 0)
    .sort((a, b) => a.min - b.min)
  return [1_000, 10_000, 100_000, 1_000_000].map((credits) => {
    const tier = [...tiers].reverse().find((t) => credits >= t.min)
    const price = tier?.price ?? def
    return { credits, price, total: Math.ceil((credits * price) / 100) }
  })
}

function addTier(channel: string) {
  const list = (drafts[channel] ??= [])
  // The first tier starts at 1 credit.
  list.push({ min: list.length ? '' : '1', price: '' })
}
function removeTier(channel: string, index: number) {
  drafts[channel]?.splice(index, 1)
}

async function save(channel: string) {
  const tiers = (drafts[channel] ?? [])
    .filter((t) => String(t.min).trim() || String(t.price).trim())
    .map((t) => ({ min_credits: Number(t.min), price_cents: Number(t.price) }))
  if (await run(() => api.put(`/admin/pricing/${channel}`, { tiers }), 'Prices saved')) void prices.reload()
}
</script>

<template>
  <PageHeader title="Pricing" description="Volume prices for every company without a negotiated price. Set a company's own price on its page." />
  <Alert v-if="prices.error.value" variant="destructive">{{ prices.error.value }}</Alert>
  <div v-else-if="!prices.data.value" class="grid gap-4 xl:grid-cols-3"><Skeleton v-for="i in 3" :key="i" class="h-72 rounded-xl" /></div>
  <div v-else class="grid gap-4 xl:grid-cols-3">
    <Card v-for="c in channels" :key="c.key">
      <CardHeader>
        <CardTitle>{{ c.label }}</CardTitle>
        <CardDescription>
          Default {{ kes(prices.data.value[c.key]?.default_price_cents ?? 0) }} {{ c.unit }} (from the server settings). Tiers below override it from the volume you set.
        </CardDescription>
      </CardHeader>
      <CardContent class="grid gap-4">
        <div class="grid gap-2">
          <div class="text-muted-foreground grid grid-cols-[1fr_1fr_auto] gap-2 text-xs font-medium">
            <span>From (credits)</span><span>Price (cents)</span><span class="w-7" />
          </div>
          <div v-for="(t, i) in drafts[c.key]" :key="i" class="grid grid-cols-[1fr_1fr_auto] items-center gap-2">
            <Input v-model="t.min" type="number" min="1" step="1" :aria-label="`${c.label} tier ${i + 1}: from how many credits`" />
            <Input v-model="t.price" type="number" min="1" step="1" :aria-label="`${c.label} tier ${i + 1}: price in cents`" />
            <Button size="icon-sm" variant="ghost" :aria-label="`Remove tier ${i + 1}`" @click="removeTier(c.key, i)"><Trash2 /></Button>
          </div>
          <p v-if="!drafts[c.key]?.length" class="text-muted-foreground text-sm">No tiers: everyone pays the default.</p>
          <div>
            <Button size="sm" variant="ghost" @click="addTier(c.key)"><Plus /> Add tier</Button>
          </div>
        </div>

        <div class="bg-muted/40 rounded-lg border p-3">
          <p class="text-muted-foreground mb-2 text-xs font-medium">What a top-up costs</p>
          <dl class="grid grid-cols-[1fr_auto_auto] gap-x-4 gap-y-1 text-sm tabular-nums">
            <template v-for="e in examples(c.key)" :key="e.credits">
              <dt>{{ formatNumber(e.credits) }} credits</dt>
              <dd class="text-muted-foreground">{{ kes(e.price) }} each</dd>
              <dd class="text-right font-medium">{{ formatKes(e.total) }}</dd>
            </template>
          </dl>
        </div>

        <div><Button size="sm" :disabled="!session.isSenior" @click="save(c.key)">Save {{ c.label }} prices</Button></div>
      </CardContent>
    </Card>
  </div>
</template>
