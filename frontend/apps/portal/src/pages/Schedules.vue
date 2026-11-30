<script setup lang="ts">
import { Badge, Button, confirm, DataTable, formatDate, formatNumber, PageHeader, type Column } from '@stemic/ui'
import { Pause, Play, Plus, X } from 'lucide-vue-next'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { statusVariant } from '../status'
import { useSession } from '../stores/session'
import type { Schedule } from '../types'

/** Sends set for later or on repeat: see what's coming, pause, resume or cancel. */
const router = useRouter()
const session = useSession()
const schedules = useResource(() => api.get<Schedule[]>('/v1/schedules', { limit: 200 }), [] as Schedule[])

const repeatLabel: Record<string, string> = { none: 'Once', daily: 'Every day', weekly: 'Every week' }
const channelName = (c: string) => (c === 'sms' ? 'SMS' : c === 'email' ? 'Email' : c)
const canChange = (s: Schedule) => session.can(s.channel === 'email' ? 'email:send' : 'sms:send')
const open = (s: Schedule) => s.status === 'active' || s.status === 'paused'

const columns: Column[] = [
  { key: 'name', label: 'Name' },
  { key: 'channel', label: 'Channel' },
  { key: 'next_run_at', label: 'Next send' },
  { key: 'repeat', label: 'Repeat' },
  { key: 'status', label: 'Status' },
  { key: 'run_count', label: 'Sent', align: 'right' },
  { key: 'last', label: 'Last send' },
  { key: 'actions', label: '', align: 'right' },
]

async function pause(s: Schedule) {
  if (await run(() => api.post(`/v1/schedules/${s.id}/pause`), 'Paused')) void schedules.reload()
}
async function resume(s: Schedule) {
  if (await run(() => api.post(`/v1/schedules/${s.id}/resume`), 'Resumed')) void schedules.reload()
}
async function cancel(s: Schedule) {
  if (!(await confirm({ title: `Cancel "${s.name}"?`, description: 'Nothing more is sent from it. Messages already sent are not affected.', confirmLabel: 'Cancel it', destructive: true }))) return
  if (await run(() => api.del(`/v1/schedules/${s.id}`), 'Cancelled')) void schedules.reload()
}
</script>

<template>
  <PageHeader title="Scheduled" description="Messages set to go out later or on repeat.">
    <template #actions>
      <Button v-if="session.can('sms:send') || session.can('email:send')" size="sm" @click="router.push({ name: 'send' })"><Plus /> Schedule a message</Button>
    </template>
  </PageHeader>

  <DataTable
    :columns="columns"
    :rows="schedules.data.value"
    :loading="schedules.loading.value"
    empty-title="Nothing scheduled"
    empty-description="On the Send page, tick “Send later” to send at a set time or on repeat."
  >
    <template #cell-name="{ row }">
      <span v-if="(row as Schedule).name" class="font-medium">{{ (row as Schedule).name }}</span>
      <span v-else class="text-muted-foreground">Untitled</span>
    </template>
    <template #cell-channel="{ row }">{{ channelName((row as Schedule).channel) }}</template>
    <template #cell-next_run_at="{ row }">
      <span v-if="open(row as Schedule)">{{ formatDate((row as Schedule).next_run_at) }}</span>
      <span v-else class="text-muted-foreground">—</span>
    </template>
    <template #cell-repeat="{ row }">{{ repeatLabel[(row as Schedule).repeat] ?? (row as Schedule).repeat }}</template>
    <template #cell-status="{ row }">
      <Badge :variant="statusVariant((row as Schedule).status)">{{ (row as Schedule).status }}</Badge>
      <p v-if="(row as Schedule).last_error" class="text-destructive mt-1 max-w-xs text-xs">{{ (row as Schedule).last_error }}</p>
    </template>
    <template #cell-run_count="{ row }">{{ formatNumber((row as Schedule).run_count) }}</template>
    <template #cell-last="{ row }">
      <RouterLink v-if="(row as Schedule).last_batch_id" :to="{ name: 'batch', params: { id: (row as Schedule).last_batch_id! } }" class="hover:underline">
        {{ formatDate((row as Schedule).last_run_at ?? (row as Schedule).created_at) }}
      </RouterLink>
      <span v-else class="text-muted-foreground">Not yet</span>
    </template>
    <template #cell-actions="{ row }">
      <div v-if="open(row as Schedule) && canChange(row as Schedule)" class="flex justify-end gap-1">
        <Button v-if="(row as Schedule).status === 'active'" size="sm" variant="ghost" @click="pause(row as Schedule)"><Pause /> Pause</Button>
        <Button v-else size="sm" variant="ghost" @click="resume(row as Schedule)"><Play /> Resume</Button>
        <Button size="sm" variant="ghost" class="text-destructive" @click="cancel(row as Schedule)"><X /> Cancel</Button>
      </div>
    </template>
  </DataTable>
</template>
