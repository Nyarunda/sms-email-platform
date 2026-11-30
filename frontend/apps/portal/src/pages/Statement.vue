<script setup lang="ts">
import { Badge, DataTable, formatCents, formatDate, formatNumber, PageHeader } from '@stemic/ui'
import { api } from '../api'
import { useResource } from '../composables/useResource'
import type { Transaction } from '../types'

const transactions = useResource(() => api.get<Transaction[]>('/v1/account/transactions', { limit: 200 }), [] as Transaction[])
const label: Record<string, string> = { topup: 'Top-up', debit: 'Sent', refund: 'Refund', adjustment: 'Adjustment', bonus: 'Bonus' }

/** Sends and refunds point at the message they were for ("retry:" when failed ones were sent again). */
function messageId(t: Transaction): string | null {
  if (t.kind !== 'debit' && t.kind !== 'refund') return null
  const match = /^(?:retry:)?([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i.exec(t.reference ?? '')
  return match?.[1] ?? null
}
</script>

<template>
  <PageHeader title="Statement" description="Every credit in and out of your account." />
  <DataTable
    :columns="[
      { key: 'created_at', label: 'Date' },
      { key: 'kind', label: 'Type' },
      { key: 'channel', label: 'Channel' },
      { key: 'amount', label: 'Credits', align: 'right' },
      { key: 'balance_after', label: 'Balance', align: 'right' },
      { key: 'amount_paid_cents', label: 'Paid', align: 'right' },
      { key: 'reference', label: 'Reference' },
    ]"
    :rows="transactions.data.value"
    :loading="transactions.loading.value"
    empty-title="No transactions yet"
  >
    <template #cell-created_at="{ row }">{{ formatDate((row as Transaction).created_at) }}</template>
    <template #cell-kind="{ row }"><Badge variant="outline">{{ label[(row as Transaction).kind] ?? (row as Transaction).kind }}</Badge></template>
    <template #cell-channel="{ row }"><span class="uppercase">{{ (row as Transaction).channel }}</span></template>
    <template #cell-amount="{ row }">
      <span :class="(row as Transaction).amount < 0 ? 'text-destructive' : 'text-success'" class="tabular-nums">
        {{ (row as Transaction).amount > 0 ? '+' : '' }}{{ formatNumber((row as Transaction).amount) }}
      </span>
    </template>
    <template #cell-balance_after="{ row }">{{ formatNumber((row as Transaction).balance_after) }}</template>
    <template #cell-amount_paid_cents="{ row }">{{ (row as Transaction).amount_paid_cents ? formatCents((row as Transaction).amount_paid_cents) : '—' }}</template>
    <template #cell-reference="{ row }">
      <RouterLink v-if="messageId(row as Transaction)" :to="{ name: 'batch', params: { id: messageId(row as Transaction)! } }" class="text-sm font-medium hover:underline">
        View message
      </RouterLink>
      <span v-else class="text-muted-foreground font-mono text-xs">{{ (row as Transaction).reference ?? '' }}</span>
    </template>
  </DataTable>
</template>
