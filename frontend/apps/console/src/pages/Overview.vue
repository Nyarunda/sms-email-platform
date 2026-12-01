<script setup lang="ts">
import { Alert, Card, CardContent, CardHeader, CardTitle, DataTable, formatKes, formatNumber, PageHeader, Skeleton, StatCard } from '@stemic/ui'
import { onMounted, ref } from 'vue'
import { api } from '../api'
import type { Overview } from '../types'

const data = ref<Overview | null>(null)
const error = ref<string | null>(null)
onMounted(async () => {
  try {
    data.value = await api.get<Overview>('/admin/stats/overview')
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  }
})
const sentToday = (channel: string) => data.value?.messages[channel]?.sent?.last_24h ?? 0
</script>

<template>
  <PageHeader title="Platform overview" description="Companies, traffic, money and queues right now." />
  <Alert v-if="error" variant="destructive">{{ error }}</Alert>
  <div v-else-if="!data" class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4"><Skeleton v-for="i in 4" :key="i" class="h-36 rounded-xl" /></div>
  <template v-else>
    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard label="Revenue (30 days)" :value="formatKes(data.revenue_kes.last_30d)" :footer="`${formatKes(data.revenue_kes.last_24h)} in the last 24 h`" :hint="`${formatKes(data.revenue_kes.last_7d)} in the last 7 days`" />
      <StatCard label="Companies" :value="formatNumber(data.companies.total)" :footer="`${formatNumber(data.companies.active)} active`" />
      <StatCard label="SMS sent (24 h)" :value="formatNumber(sentToday('sms'))" :footer="`${formatNumber(data.credits_sold_30d.sms)} credits sold in 30 days`" />
      <StatCard label="Email sent (24 h)" :value="formatNumber(sentToday('email'))" :footer="`${formatNumber(data.credits_sold_30d.email)} credits sold in 30 days`" />
    </div>
    <Alert v-if="data.mpesa.needs_review > 0" variant="warning" class="mt-4">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span>{{ data.mpesa.needs_review }} M-Pesa {{ data.mpesa.needs_review === 1 ? 'payment needs' : 'payments need' }} a person to check {{ data.mpesa.needs_review === 1 ? 'it' : 'them' }}.</span>
        <RouterLink :to="{ name: 'reviews' }" class="font-medium underline">Review</RouterLink>
      </div>
    </Alert>
    <div class="mt-4 grid gap-4 lg:grid-cols-2">
      <Card>
        <CardHeader><CardTitle>Queues</CardTitle></CardHeader>
        <CardContent>
          <DataTable
            :columns="[
              { key: 'channel', label: 'Channel' },
              { key: 'queued', label: 'Queued', align: 'right' },
              { key: 'sending', label: 'Sending', align: 'right' },
              { key: 'oldest_due_seconds', label: 'Oldest waiting', align: 'right' },
            ]"
            :rows="data.queue"
            row-key="channel"
            empty-title="Queues are empty"
          >
            <template #cell-oldest_due_seconds="{ value }">{{ value === null ? '—' : `${value}s` }}</template>
          </DataTable>
        </CardContent>
      </Card>
      <Card>
        <CardHeader><CardTitle>Busiest companies (7 days)</CardTitle></CardHeader>
        <CardContent>
          <DataTable
            :columns="[
              { key: 'name', label: 'Company' },
              { key: 'messages', label: 'Messages', align: 'right' },
              { key: 'credits', label: 'Credits', align: 'right' },
            ]"
            :rows="data.top_companies_7d"
            empty-title="No sends this week"
          >
            <template #cell-name="{ row }">
              <RouterLink :to="{ name: 'company', params: { id: (row as Overview['top_companies_7d'][number]).id } }" class="font-medium hover:underline">
                {{ (row as Overview['top_companies_7d'][number]).name }}
              </RouterLink>
            </template>
          </DataTable>
        </CardContent>
      </Card>
    </div>
  </template>
</template>
