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
  formatDate,
  formatNumber,
  PageHeader,
  StatCard,
} from '@stemic/ui'
import { ArrowLeft, Ban, RefreshCw, RotateCcw } from 'lucide-vue-next'
import { computed, onBeforeUnmount, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import { useSession } from '../stores/session'
import type { BatchStatus } from '../types'

const route = useRoute()
const router = useRouter()
const session = useSession()
const id = computed(() => String(route.params.id))
const batch = useResource(() => api.get<BatchStatus>(`/v1/batches/${encodeURIComponent(id.value)}`), null as BatchStatus | null)

// Keep refreshing while messages are still going out.
const timer = setInterval(() => {
  if (batch.data.value && !batch.data.value.finished && !batch.loading.value) void batch.reload()
}, 5000)
onBeforeUnmount(() => clearInterval(timer))
watch(id, () => void batch.reload())

const canChange = computed(() => {
  const b = batch.data.value
  return !!b && session.can(b.channel === 'email' ? 'email:send' : b.channel === 'whatsapp' ? 'whatsapp:send' : 'sms:send')
})
type Failure = BatchStatus['failures'][number]
const reason = (row: unknown) => (row as Failure).error ?? 'failed'
const pending = computed(() => (batch.data.value ? batch.data.value.queued : 0))

async function cancel() {
  if (!(await confirm({ title: 'Cancel unsent messages?', description: `${pending.value} message(s) not sent yet will be cancelled and their credits refunded.`, confirmLabel: 'Cancel them', destructive: true }))) return
  if (await run(() => api.post(`/v1/batches/${encodeURIComponent(id.value)}/cancel`), 'Cancelled and refunded')) void batch.reload()
}
async function retry() {
  if (!(await confirm({ title: 'Send the failed ones again?', description: 'They are charged again.', confirmLabel: 'Retry' }))) return
  const result = await run(() => api.post<{ batch_id: string }>(`/v1/batches/${encodeURIComponent(id.value)}/retry-failed`), 'Retry queued')
  if (result?.batch_id) await router.push({ name: 'batch', params: { id: result.batch_id } })
}
</script>

<template>
  <PageHeader title="Batch" :description="batch.data.value ? `${batch.data.value.channel.toUpperCase()} · created ${formatDate(batch.data.value.created_at)}` : undefined">
    <template #actions>
      <Button size="sm" variant="ghost" @click="router.push({ name: 'messages' })"><ArrowLeft /> Messages</Button>
      <Button size="sm" variant="outline" :loading="batch.loading.value" @click="batch.reload()"><RefreshCw /> Refresh</Button>
      <Button size="sm" v-if="canChange && pending > 0" variant="outline" @click="cancel"><Ban /> Cancel unsent</Button>
      <Button size="sm" v-if="canChange && (batch.data.value?.failed ?? 0) > 0" @click="retry"><RotateCcw /> Retry failed</Button>
    </template>
  </PageHeader>

  <Alert v-if="batch.error.value" variant="destructive">{{ batch.error.value }}</Alert>
  <template v-else-if="batch.data.value">
    <Alert v-if="batch.data.value.approval_status === 'pending'" variant="warning" class="mb-4">
      This send is waiting for someone with approval rights to check it.
    </Alert>
    <Alert v-else-if="batch.data.value.approval_status === 'rejected'" variant="destructive" class="mb-4">
      Not approved: {{ batch.data.value.review_note }}. Credits were refunded.
    </Alert>
    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard label="Recipients" :value="formatNumber(batch.data.value.total)" :footer="`${formatNumber(batch.data.value.credits_charged)} credits charged`" />
      <StatCard label="Sent" :value="formatNumber(batch.data.value.sent)" :footer="`${formatNumber(batch.data.value.queued + batch.data.value.sending)} still queued`" />
      <StatCard label="Delivered" :value="formatNumber(batch.data.value.delivered)" :footer="`${formatNumber(batch.data.value.undelivered)} not delivered`" />
      <StatCard label="Failed" :value="formatNumber(batch.data.value.failed)" :footer="`${formatNumber(batch.data.value.cancelled)} cancelled · ${formatNumber(batch.data.value.unknown)} unknown`" />
    </div>
    <Card class="mt-4">
      <CardHeader>
        <CardTitle class="flex items-center gap-2">
          Progress
          <Badge :variant="batch.data.value.finished ? 'success' : 'warning'">{{ batch.data.value.finished ? 'Finished' : 'Sending' }}</Badge>
        </CardTitle>
        <CardDescription>Failures, with the provider's reason.</CardDescription>
      </CardHeader>
      <CardContent>
        <DataTable
          :columns="[
            { key: 'recipient', label: 'Recipient' },
            { key: 'error', label: 'Reason' },
          ]"
          :rows="batch.data.value.failures"
          row-key="recipient"
          empty-title="No failures"
        >
          <template #cell-error="{ row }"><Badge :variant="statusVariant('failed')">{{ reason(row) }}</Badge></template>
        </DataTable>
      </CardContent>
    </Card>
  </template>
</template>
