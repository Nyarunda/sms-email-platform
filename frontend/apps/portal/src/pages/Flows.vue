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
  formatDate,
  formatNumber,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  type Column,
} from '@stemic/ui'
import { Plus } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Flow, FlowDefinition, FlowSummary, UssdCodeView } from '../types'

/** USSD menus people dial, and surveys sent by SMS: both built from screens. */
const router = useRouter()
const session = useSession()
const flows = useResource(() => api.get<FlowSummary[]>('/v1/flows'), [] as FlowSummary[])
const codes = useResource(() => api.get<UssdCodeView[]>('/v1/ussd-codes'), [] as UssdCodeView[])
const ussdFlows = computed(() => flows.data.value.filter((f) => f.kind === 'ussd'))

/** Ready-made starting points, so nobody faces an empty page. */
const STARTERS: Record<string, { label: string; kind: 'ussd' | 'survey'; definition: FlowDefinition }> = {
  ussd: {
    label: 'USSD menu: balance and support',
    kind: 'ussd',
    definition: {
      start: 'home',
      nodes: {
        home: {
          type: 'menu',
          text: 'Welcome to {{company}}',
          save_as: 'choice',
          options: [
            { label: 'Check my balance', next: 'account' },
            { label: 'Talk to us', next: 'callback' },
          ],
        },
        account: { type: 'input', text: 'Enter your account number', save_as: 'account', kind: 'number', next: 'balance' },
        balance: { type: 'end', text: 'We will SMS the balance for account {{account}} shortly.' },
        callback: { type: 'end', text: 'Thank you. We will call you back within one hour.' },
      },
    },
  },
  survey: {
    label: 'Survey: customer satisfaction',
    kind: 'survey',
    definition: {
      start: 'rate',
      nodes: {
        rate: {
          type: 'input',
          text: 'How happy are you with our service? Reply 1 (not at all) to 5 (very).',
          save_as: 'rating',
          kind: 'rating',
          next: 'thanks',
          branches: [{ when: { op: 'lt', value: 3 }, next: 'why' }],
        },
        why: { type: 'input', text: "Sorry to hear that. What should we improve?", save_as: 'improve', next: 'thanks' },
        thanks: { type: 'end', text: 'Thank you for your feedback!' },
      },
    },
  },
  blank_survey: {
    label: 'Survey: start from one question',
    kind: 'survey',
    definition: {
      start: 'q1',
      nodes: {
        q1: { type: 'input', text: 'Your question here', save_as: 'answer', next: 'end' },
        end: { type: 'end', text: 'Thank you!' },
      },
    },
  },
}

const open = ref(false)
const form = reactive({ name: '', starter: 'ussd' })
async function create() {
  const starter = STARTERS[form.starter]!
  // The welcome text uses the company name.
  const name = JSON.stringify(session.me?.client_name ?? 'us').slice(1, -1)
  const definition = JSON.parse(JSON.stringify(starter.definition).replaceAll('{{company}}', name)) as FlowDefinition
  const flow = await run(() => api.post<Flow>('/v1/flows', { name: form.name.trim(), kind: starter.kind, definition }))
  if (flow) await router.push({ name: 'flow', params: { id: flow.id } })
}

async function assign(code: string, flowId: string) {
  if (await run(() => api.post('/v1/ussd-codes/assign', { code, flow_id: flowId || null }), flowId ? 'This menu now answers on ' + code : 'Code switched off')) {
    void codes.reload()
  }
}

const statusVariant = (s: string) => (s === 'live' ? 'success' : s === 'closed' ? 'secondary' : 'warning')
const columns: Column[] = [
  { key: 'name', label: 'Name' },
  { key: 'kind', label: 'Kind' },
  { key: 'status', label: 'Status' },
  { key: 'sessions', label: 'People', align: 'right' },
  { key: 'completed', label: 'Finished', align: 'right' },
  { key: 'updated_at', label: 'Changed' },
]
</script>

<template>
  <PageHeader title="USSD and surveys" description="Menus people dial (like *384*12#) and surveys sent by SMS. Try them in the phone simulator before going live.">
    <template #actions>
      <Button v-if="session.can('flows:manage')" size="sm" @click="open = true"><Plus /> New</Button>
    </template>
  </PageHeader>

  <Card v-if="codes.data.value.length" class="mb-4">
    <CardHeader>
      <CardTitle>Your USSD codes</CardTitle>
      <CardDescription>Choose which live menu answers when someone dials each code.</CardDescription>
    </CardHeader>
    <CardContent class="grid gap-2">
      <div v-for="c in codes.data.value" :key="c.code" class="flex flex-wrap items-center justify-between gap-3 rounded-lg border px-3 py-2">
        <span class="font-mono text-base font-medium">{{ c.code }}</span>
        <NativeSelect
          size="sm"
          class="w-72"
          :model-value="c.flow_id ?? ''"
          :options="[{ value: '', label: 'Nothing (switched off)' }, ...ussdFlows.map((f) => ({ value: f.id, label: `${f.name}${f.status === 'live' ? '' : ` (${f.status})`}` }))]"
          :aria-label="`Menu for ${c.code}`"
          @update:model-value="(v) => assign(c.code, v ?? '')"
        />
      </div>
    </CardContent>
  </Card>

  <Alert v-if="flows.error.value" variant="destructive">{{ flows.error.value }}</Alert>
  <DataTable
    v-else
    :columns="columns"
    :rows="flows.data.value"
    :loading="flows.loading.value"
    empty-title="No menus or surveys yet"
    empty-description="Start from a ready-made example and change it to fit."
  >
    <template #cell-name="{ row }">
      <RouterLink :to="{ name: 'flow', params: { id: (row as FlowSummary).id } }" class="font-medium hover:underline">{{ (row as FlowSummary).name }}</RouterLink>
    </template>
    <template #cell-kind="{ row }">{{ (row as FlowSummary).kind === 'ussd' ? 'USSD menu' : 'SMS survey' }}</template>
    <template #cell-status="{ row }"><Badge :variant="statusVariant((row as FlowSummary).status)" class="capitalize">{{ (row as FlowSummary).status }}</Badge></template>
    <template #cell-sessions="{ row }">{{ formatNumber((row as FlowSummary).sessions) }}</template>
    <template #cell-completed="{ row }">{{ formatNumber((row as FlowSummary).completed) }}</template>
    <template #cell-updated_at="{ row }">{{ formatDate((row as FlowSummary).updated_at) }}</template>
  </DataTable>

  <Dialog v-model:open="open" title="New menu or survey" description="It starts as a draft: nobody sees it until you make it live.">
    <form id="flow-form" class="grid gap-4" @submit.prevent="create">
      <FormField label="Name" for="f-name" required><Input id="f-name" v-model="form.name" required maxlength="100" placeholder="Customer care menu" /></FormField>
      <FormField label="Start from" for="f-starter">
        <NativeSelect id="f-starter" v-model="form.starter" :options="Object.entries(STARTERS).map(([value, s]) => ({ value, label: s.label }))" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="open = false">Cancel</Button>
      <Button type="submit" form="flow-form">Create and edit</Button>
    </template>
  </Dialog>
</template>
