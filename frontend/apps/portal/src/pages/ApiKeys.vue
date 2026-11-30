<script setup lang="ts">
import { Alert, Badge, Button, Checkbox, confirm, DataTable, Dialog, FormField, formatDate, Input, PageHeader } from '@stemic/ui'
import { Copy, KeyRound, Plus } from 'lucide-vue-next'
import { ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { ApiKey } from '../types'

/** What an API key may be given (never people-only rights like team or billing changes). */
const scopes = [
  { value: 'sms:send', label: 'Send SMS' },
  { value: 'email:send', label: 'Send email (and SMTP)' },
  { value: 'whatsapp:send', label: 'Send WhatsApp' },
  { value: 'batches:read', label: 'Read messages and delivery status' },
  { value: 'contacts:manage', label: 'Manage contacts and groups' },
  { value: 'templates:manage', label: 'Manage templates' },
  { value: 'flows:manage', label: 'Manage USSD menus and surveys' },
  { value: 'stats:read', label: 'Read statistics' },
  { value: 'account:read', label: 'Read balances' },
  { value: 'transactions:read', label: 'Read the statement' },
  { value: 'notifications:read', label: 'Read notifications' },
]
const keys = useResource(() => api.get<ApiKey[]>('/v1/api-keys'), [] as ApiKey[])
const open = ref(false)
const name = ref('')
const chosen = ref<string[]>(['sms:send', 'batches:read'])
const created = ref<string | null>(null)

async function create() {
  const result = await run(() => api.post<{ api_key: string }>('/v1/api-keys', { name: name.value.trim(), scopes: chosen.value }))
  if (!result) return
  created.value = result.api_key
  name.value = ''
  void keys.reload()
}
async function copy() {
  if (created.value) await run(() => navigator.clipboard.writeText(created.value!), 'Copied')
}
async function revoke(key: ApiKey) {
  if (!(await confirm({ title: `Revoke ${key.name}?`, description: 'Software using this key stops working straight away.', confirmLabel: 'Revoke', destructive: true }))) return
  if (await run(() => api.del(`/v1/api-keys/${key.id}`), 'Key revoked')) void keys.reload()
}
function close() {
  open.value = false
  created.value = null
}
</script>

<template>
  <PageHeader title="API keys" description="For your software to send messages through Stemic. Also the password for SMTP.">
    <template #actions><Button size="sm" @click="open = true"><Plus /> Create key</Button></template>
  </PageHeader>

  <DataTable
    :columns="[
      { key: 'name', label: 'Name' },
      { key: 'key_prefix', label: 'Key' },
      { key: 'scopes', label: 'Can' },
      { key: 'created_at', label: 'Created' },
      { key: 'revoked_at', label: 'Status' },
    ]"
    :rows="keys.data.value"
    :loading="keys.loading.value"
    empty-title="No API keys yet"
    empty-description="Create one for each app, so you can revoke them separately."
  >
    <template #cell-key_prefix="{ row }"><code class="text-xs">{{ (row as ApiKey).key_prefix }}…</code></template>
    <template #cell-scopes="{ row }">
      <div class="flex max-w-md flex-wrap gap-1"><Badge v-for="s in (row as ApiKey).scopes" :key="s" variant="outline">{{ s }}</Badge></div>
    </template>
    <template #cell-created_at="{ row }">{{ formatDate((row as ApiKey).created_at) }}</template>
    <template #cell-revoked_at="{ row }">
      <Badge :variant="(row as ApiKey).revoked_at ? 'secondary' : 'success'">{{ (row as ApiKey).revoked_at ? 'Revoked' : 'Active' }}</Badge>
    </template>
    <template #actions="{ row }">
      <Button v-if="!(row as ApiKey).revoked_at" size="sm" variant="ghost" class="text-destructive" @click="revoke(row as ApiKey)">Revoke</Button>
    </template>
  </DataTable>

  <Dialog :open="open" :title="created ? 'Your new key' : 'Create an API key'" @update:open="(v) => (v ? (open = true) : close())">
    <div v-if="created" class="grid gap-3 text-sm">
      <Alert variant="warning"><KeyRound /><span class="col-start-2">Copy it now: it won't be shown again. Keep it on your server, never in a website or app.</span></Alert>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono text-xs">
        <span class="flex-1 break-all">{{ created }}</span>
        <Button size="icon" variant="ghost" aria-label="Copy key" @click="copy"><Copy /></Button>
      </div>
    </div>
    <form v-else id="create-key" class="grid gap-4" @submit.prevent="create">
      <FormField label="Name" for="k-name" hint="Where it's used, e.g. 'Website orders'." required>
        <Input id="k-name" v-model="name" required />
      </FormField>
      <fieldset class="grid gap-2">
        <legend class="mb-1 text-sm font-medium">It can</legend>
        <label v-for="scope in scopes" :key="scope.value" class="flex items-center gap-2 text-sm">
          <Checkbox
            :model-value="chosen.includes(scope.value)"
            @update:model-value="(on: boolean | undefined) => (chosen = on ? [...chosen, scope.value] : chosen.filter((s) => s !== scope.value))"
          />
          {{ scope.label }}
        </label>
      </fieldset>
    </form>
    <template #footer>
      <Button v-if="created" @click="close">Done</Button>
      <template v-else>
        <Button variant="outline" @click="close">Cancel</Button>
        <Button type="submit" form="create-key" :disabled="!chosen.length">Create key</Button>
      </template>
    </template>
  </Dialog>
</template>
