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
  Checkbox,
  Dialog,
  formatDate,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  Skeleton,
} from '@stemic/ui'
import { Pencil, Plus, Send } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { ProviderAccount, ProviderList } from '../types'

/**
 * The accounts messages go out through, per channel, in sending order. If the
 * first fails or is paused, the next takes over; with none working, the
 * server's own setting (the "fallback") is used.
 */
const session = useStaffSession()
const providers = useResource(() => api.get<ProviderList>('/admin/providers'), null as ProviderList | null)

interface Field {
  key: string
  label: string
  secret?: boolean
  required?: boolean
  hint?: string
  options?: { value: string; label: string }[]
}
/** What each kind of account needs. */
const KINDS: Record<string, Record<string, { label: string; fields: Field[] }>> = {
  sms: {
    africastalking: {
      label: "Africa's Talking",
      fields: [
        { key: 'username', label: 'Username', required: true, hint: '"sandbox" for the sandbox.' },
        { key: 'sender', label: 'Default sender ID', hint: 'Used when the company has none.' },
        { key: 'url', label: 'API address', hint: 'Empty: the live address.' },
        { key: 'api_key', label: 'API key', secret: true, required: true },
      ],
    },
    http: {
      label: 'Other (HTTP API)',
      fields: [
        { key: 'url', label: 'Send address (https)', required: true },
        { key: 'sender', label: 'Default sender ID' },
        { key: 'api_key', label: 'API key', secret: true, required: true },
      ],
    },
    console: { label: 'Test: print only', fields: [] },
    'fail-temporary': { label: 'Test: always fail, retry', fields: [] },
    'fail-permanent': { label: 'Test: always fail, refund', fields: [] },
  },
  email: {
    ses: {
      label: 'Amazon SES',
      fields: [
        { key: 'region', label: 'Region', required: true, hint: 'e.g. eu-west-1' },
        { key: 'from', label: 'From address', required: true, hint: 'A verified SES identity.' },
        { key: 'configuration_set', label: 'Configuration set', hint: 'For bounce and delivery events.' },
        { key: 'access_key_id', label: 'Access key ID', secret: true, hint: "Empty with the secret key too: the server's IAM role." },
        { key: 'secret_access_key', label: 'Secret access key', secret: true },
      ],
    },
    http: {
      label: 'Other (HTTP API)',
      fields: [
        { key: 'url', label: 'Send address (https)', required: true },
        { key: 'from', label: 'From address', required: true },
        { key: 'api_key', label: 'API key', secret: true, required: true },
      ],
    },
    console: { label: 'Test: print only', fields: [] },
    'fail-temporary': { label: 'Test: always fail, retry', fields: [] },
    'fail-permanent': { label: 'Test: always fail, refund', fields: [] },
  },
  whatsapp: {
    whatsapp_cloud: {
      label: 'WhatsApp Cloud (Meta)',
      fields: [
        { key: 'phone_number_id', label: 'Phone number ID', required: true },
        { key: 'waba_id', label: 'WhatsApp Business account ID', required: true },
        { key: 'graph_version', label: 'Graph API version', hint: 'Empty: the tested default, e.g. v21.0.' },
        { key: 'access_token', label: 'Access token', secret: true, required: true, hint: 'A permanent system-user token.' },
      ],
    },
    console: { label: 'Test: print only', fields: [] },
  },
  payments: {
    pesapal: {
      label: 'PesaPal (cards)',
      fields: [
        { key: 'environment', label: 'Environment', required: true, options: [{ value: 'sandbox', label: 'Sandbox' }, { value: 'live', label: 'Live' }] },
        { key: 'consumer_key', label: 'Consumer key', secret: true, required: true },
        { key: 'consumer_secret', label: 'Consumer secret', secret: true, required: true },
      ],
    },
    console: { label: 'Test: approve every card payment', fields: [] },
  },
}
const CHANNELS = [
  { key: 'sms', label: 'SMS', testTo: 'Your phone number' },
  { key: 'email', label: 'Email', testTo: 'Your email address' },
  { key: 'whatsapp', label: 'WhatsApp', testTo: 'Your WhatsApp number' },
  { key: 'payments', label: 'Card payments', testTo: '' },
]
const kindLabel = (channel: string, kind: string) => KINDS[channel]?.[kind]?.label ?? kind
const accountsOf = (channel: string) => (providers.data.value?.accounts ?? []).filter((a) => a.channel === channel)
const healthVariant = (s: string) => (s === 'active' ? 'success' : s === 'disabled' ? 'secondary' : 'destructive')
const healthLabel: Record<string, string> = { active: 'Working', paused: 'Paused after failures', misconfigured: 'Settings problem', disabled: 'Switched off' }

// ---- Add / edit ----
const editing = ref<{ id: string | null; channel: string } | null>(null)
const form = reactive({ name: '', kind: '', priority: '10', enabled: true, values: {} as Record<string, string> })
const fields = computed(() => (editing.value ? (KINDS[editing.value.channel]?.[form.kind]?.fields ?? []) : []))
const kindOptions = computed(() =>
  Object.entries(KINDS[editing.value?.channel ?? ''] ?? {}).map(([value, k]) => ({ value, label: k.label })),
)
const existing = computed(() => (editing.value?.id ? providers.data.value?.accounts.find((a) => a.id === editing.value!.id) : undefined))

function openAdd(channel: string) {
  const first = Object.keys(KINDS[channel] ?? {})[0] ?? ''
  Object.assign(form, { name: '', kind: first, priority: String((accountsOf(channel).length + 1) * 10), enabled: true, values: {} })
  editing.value = { id: null, channel }
}
function openEdit(a: ProviderAccount) {
  Object.assign(form, { name: a.name, kind: a.kind, priority: String(a.priority), enabled: a.is_enabled, values: { ...a.settings } })
  editing.value = { id: a.id, channel: a.channel }
}

async function save() {
  const e = editing.value
  if (!e) return
  const settings: Record<string, string> = {}
  const secret: Record<string, string> = {}
  for (const f of fields.value) {
    const v = String(form.values[f.key] ?? '').trim()
    if (!v) continue
    ;(f.secret ? secret : settings)[f.key] = v
  }
  const body: Record<string, unknown> = { name: form.name.trim(), settings, priority: Number(form.priority), is_enabled: form.enabled }
  // Editing: credentials left empty are kept as they are.
  if (!e.id || Object.keys(secret).length) body.secret = secret
  const done = e.id
    ? await run(() => api.patch(`/admin/providers/${e.id}`, body), 'Saved')
    : await run(() => api.post('/admin/providers', { ...body, channel: e.channel, kind: form.kind }), 'Account added')
  if (done) {
    editing.value = null
    void providers.reload()
  }
}

async function toggle(a: ProviderAccount) {
  if (await run(() => api.patch(`/admin/providers/${a.id}`, { is_enabled: !a.is_enabled }), a.is_enabled ? 'Switched off' : 'Switched on')) void providers.reload()
}

// ---- Test ----
const testing = ref<ProviderAccount | null>(null)
const testTo = ref('')
const testResult = ref<{ ok: boolean; text: string } | null>(null)
const testBusy = ref(false)
function openTest(a: ProviderAccount) {
  testing.value = a
  testTo.value = ''
  testResult.value = null
}
async function runTest() {
  const a = testing.value
  if (!a) return
  testBusy.value = true
  testResult.value = null
  try {
    const body = a.channel === 'payments' ? {} : { to: testTo.value.trim() }
    const r = await api.post<{ sent?: boolean; credentials_ok?: boolean; error?: string; failure?: string; provider_message_id?: string }>(`/admin/providers/${a.id}/test`, body)
    const ok = r.sent ?? r.credentials_ok ?? false
    testResult.value = ok
      ? { ok, text: a.channel === 'payments' ? 'The credentials work.' : `Sent${r.provider_message_id ? ` (provider id ${r.provider_message_id})` : ''}. Check that it arrived.` }
      : { ok, text: r.error ?? r.failure ?? 'It failed.' }
  } catch (err) {
    testResult.value = { ok: false, text: err instanceof Error ? err.message : String(err) }
  } finally {
    testBusy.value = false
  }
}

async function registerIpn(a: ProviderAccount) {
  if (await run(() => api.post(`/admin/providers/${a.id}/register-ipn`), 'Registered with PesaPal: card results will now reach us')) void providers.reload()
}
</script>

<template>
  <PageHeader title="Providers" description="Where messages and card payments go through. Accounts are tried in order; a failing one is paused and the next takes over." />
  <Alert v-if="providers.error.value" variant="destructive">{{ providers.error.value }}</Alert>
  <div v-else-if="!providers.data.value" class="grid gap-4"><Skeleton v-for="i in 3" :key="i" class="h-40 rounded-xl" /></div>
  <div v-else class="grid gap-4">
    <Card v-for="c in CHANNELS" :key="c.key">
      <CardHeader class="flex flex-row items-start justify-between gap-2">
        <div class="grid gap-1">
          <CardTitle>{{ c.label }}</CardTitle>
          <CardDescription v-if="providers.data.value.fallback[c.key]">
            Server setting: <span class="font-mono">{{ providers.data.value.fallback[c.key]!.provider }}</span>
            <Badge v-if="providers.data.value.fallback[c.key]!.in_use" variant="warning" class="ml-1">in use: no working account below</Badge>
          </CardDescription>
        </div>
        <Button v-if="session.isSenior" size="sm" variant="outline" @click="openAdd(c.key)"><Plus /> Add account</Button>
      </CardHeader>
      <CardContent class="grid gap-2">
        <p v-if="!accountsOf(c.key).length" class="text-muted-foreground text-sm">No accounts yet.</p>
        <div v-for="a in accountsOf(c.key)" :key="a.id" class="flex flex-wrap items-center justify-between gap-3 rounded-lg border p-3">
          <div class="grid min-w-0 gap-1">
            <p class="flex flex-wrap items-center gap-2 font-medium">
              <span v-if="a.sending_order" class="bg-muted text-muted-foreground rounded px-1.5 text-xs tabular-nums">#{{ a.sending_order }}</span>
              {{ a.name }}
              <span class="text-muted-foreground text-sm font-normal">{{ kindLabel(a.channel, a.kind) }}</span>
              <Badge :variant="healthVariant(a.health.state)">{{ healthLabel[a.health.state] ?? a.health.state }}</Badge>
            </p>
            <p v-if="a.health.problem || a.health.last_error" class="text-destructive text-xs">{{ a.health.problem ?? a.health.last_error }}</p>
            <p class="text-muted-foreground text-xs">
              Priority {{ a.priority }} · credentials: {{ a.secret_fields.length ? a.secret_fields.join(', ') : 'none' }} · changed {{ formatDate(a.updated_at) }}
            </p>
          </div>
          <div class="flex flex-wrap gap-1">
            <Button size="sm" variant="outline" @click="openTest(a)"><Send /> Test</Button>
            <Button v-if="a.kind === 'pesapal' && session.isSenior" size="sm" variant="outline" @click="registerIpn(a)">Register IPN</Button>
            <template v-if="session.isSenior">
              <Button size="sm" variant="ghost" @click="openEdit(a)"><Pencil /> Edit</Button>
              <Button size="sm" variant="ghost" @click="toggle(a)">{{ a.is_enabled ? 'Switch off' : 'Switch on' }}</Button>
            </template>
          </div>
        </div>
      </CardContent>
    </Card>
  </div>

  <Dialog :open="!!editing" :title="editing?.id ? `Edit ${existing?.name ?? 'account'}` : 'Add an account'" @update:open="(v) => !v && (editing = null)">
    <form id="provider-form" class="grid gap-4" @submit.prevent="save">
      <FormField label="Name" for="pv-name" required hint="Shown to staff, e.g. 'AT main' or 'SES Ireland'."><Input id="pv-name" v-model="form.name" required maxlength="100" /></FormField>
      <FormField v-if="!editing?.id" label="Kind" for="pv-kind"><NativeSelect id="pv-kind" v-model="form.kind" :options="kindOptions" /></FormField>
      <template v-for="f in fields" :key="f.key">
        <FormField :label="f.label" :for="`pv-${f.key}`" :required="f.required && !(f.secret && editing?.id)" :hint="f.secret && editing?.id ? 'Leave empty to keep the saved value. To change credentials, enter all of them.' : f.hint">
          <NativeSelect v-if="f.options" :id="`pv-${f.key}`" v-model="form.values[f.key]" :options="f.options" placeholder="Choose" />
          <Input v-else :id="`pv-${f.key}`" v-model="form.values[f.key]" :type="f.secret ? 'password' : 'text'" autocomplete="off" :required="f.required && !(f.secret && editing?.id)" />
        </FormField>
      </template>
      <div class="grid grid-cols-2 items-end gap-3">
        <FormField label="Priority" for="pv-priority" hint="Lower goes first."><Input id="pv-priority" v-model="form.priority" type="number" step="1" /></FormField>
        <label class="flex h-8 items-center gap-2 text-sm"><Checkbox v-model="form.enabled" /> Switched on</label>
      </div>
    </form>
    <template #footer>
      <Button variant="outline" @click="editing = null">Cancel</Button>
      <Button type="submit" form="provider-form">{{ editing?.id ? 'Save' : 'Add account' }}</Button>
    </template>
  </Dialog>

  <Dialog :open="!!testing" :title="`Test ${testing?.name ?? ''}`" :description="testing?.channel === 'payments' ? 'Checks the credentials with the provider.' : 'Sends one real message through this account only, even if it is switched off. Not charged to any company.'" @update:open="(v) => !v && (testing = null)">
    <form id="test-form" class="grid gap-4" @submit.prevent="runTest">
      <FormField v-if="testing && testing.channel !== 'payments'" :label="CHANNELS.find((c) => c.key === testing!.channel)?.testTo ?? 'To'" for="pv-to" required>
        <Input id="pv-to" v-model="testTo" required :type="testing.channel === 'email' ? 'email' : 'text'" :placeholder="testing.channel === 'email' ? 'you@stemic.co.ke' : '0712345678'" />
      </FormField>
      <Alert v-if="testResult" :variant="testResult.ok ? 'success' : 'destructive'">{{ testResult.text }}</Alert>
    </form>
    <template #footer>
      <Button variant="outline" @click="testing = null">Close</Button>
      <Button type="submit" form="test-form" :loading="testBusy">{{ testing?.channel === 'payments' ? 'Check credentials' : 'Send test' }}</Button>
    </template>
  </Dialog>
</template>
