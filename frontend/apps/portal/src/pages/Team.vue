<script setup lang="ts">
import { Badge, Button, confirm, DataTable, Dialog, FormField, formatDate, Input, NativeSelect, PageHeader } from '@stemic/ui'
import { Copy, UserPlus } from 'lucide-vue-next'
import { reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { TeamMember } from '../types'

const roles = [
  { value: 'admin', label: 'Admin: everything except billing ownership' },
  { value: 'developer', label: 'Developer: API keys, webhooks, sending' },
  { value: 'billing', label: 'Billing: top-ups and statements' },
  { value: 'sender', label: 'Sender: send messages and manage contacts' },
  { value: 'viewer', label: 'Viewer: read only' },
]
const users = useResource(() => api.get<TeamMember[]>('/v1/users'), [] as TeamMember[])
const open = ref(false)
const form = reactive({ name: '', email: '', role: 'sender' })
const created = ref<{ email: string; password: string } | null>(null)

async function add() {
  const result = await run(() => api.post<{ temporary_password: string }>('/v1/users', { name: form.name.trim(), email: form.email.trim(), role: form.role }))
  if (!result) return
  created.value = { email: form.email.trim(), password: result.temporary_password }
  Object.assign(form, { name: '', email: '', role: 'sender' })
  void users.reload()
}
async function setActive(user: TeamMember, active: boolean) {
  if (!active && !(await confirm({ title: `Deactivate ${user.email}?`, description: 'They are signed out and can\'t sign in again until reactivated.', confirmLabel: 'Deactivate', destructive: true }))) return
  if (await run(() => api.patch(`/v1/users/${user.id}`, { is_active: active }), active ? 'Reactivated' : 'Deactivated')) void users.reload()
}
async function changeRole(user: TeamMember, role: string) {
  if (await run(() => api.patch(`/v1/users/${user.id}`, { role }), 'Role changed')) void users.reload()
}
async function copyPassword() {
  if (created.value) await run(() => navigator.clipboard.writeText(created.value!.password), 'Copied')
}
function close() {
  open.value = false
  created.value = null
}
</script>

<template>
  <PageHeader title="Team" description="People who can sign in to your account, and what each may do.">
    <template #actions><Button size="sm" @click="open = true"><UserPlus /> Add person</Button></template>
  </PageHeader>

  <DataTable
    :columns="[
      { key: 'name', label: 'Name' },
      { key: 'email', label: 'Email' },
      { key: 'role', label: 'Role' },
      { key: 'is_active', label: 'Status' },
      { key: 'created_at', label: 'Added' },
    ]"
    :rows="users.data.value"
    :loading="users.loading.value"
  >
    <template #cell-role="{ row }">
      <Badge v-if="(row as TeamMember).role === 'owner'" variant="secondary">owner</Badge>
      <NativeSelect
        v-else
        :model-value="(row as TeamMember).role"
        class="w-36"
        :aria-label="`Role for ${(row as TeamMember).email}`"
        :options="roles.map((r) => ({ value: r.value, label: r.value }))"
        @update:model-value="(role) => role && changeRole(row as TeamMember, role)"
      />
    </template>
    <template #cell-is_active="{ row }"><Badge :variant="(row as TeamMember).is_active ? 'success' : 'secondary'">{{ (row as TeamMember).is_active ? 'Active' : 'Deactivated' }}</Badge></template>
    <template #cell-created_at="{ row }">{{ formatDate((row as TeamMember).created_at) }}</template>
    <template #actions="{ row }">
      <template v-if="(row as TeamMember).role !== 'owner'">
        <Button v-if="(row as TeamMember).is_active" size="sm" variant="ghost" class="text-destructive" @click="setActive(row as TeamMember, false)">Deactivate</Button>
        <Button v-else size="sm" variant="ghost" @click="setActive(row as TeamMember, true)">Reactivate</Button>
      </template>
    </template>
  </DataTable>

  <Dialog :open="open" :title="created ? 'Person added' : 'Add a person'" @update:open="(v) => (v ? (open = true) : close())">
    <div v-if="created" class="grid gap-3 text-sm">
      <p>Give <strong>{{ created.email }}</strong> this temporary password privately. They choose their own when they first sign in.</p>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono">
        <span class="flex-1 break-all">{{ created.password }}</span>
        <Button size="icon" variant="ghost" aria-label="Copy password" @click="copyPassword"><Copy /></Button>
      </div>
      <p class="text-muted-foreground text-xs">It won't be shown again.</p>
    </div>
    <form v-else id="add-user" class="grid gap-4" @submit.prevent="add">
      <FormField label="Name" for="u-name" required><Input id="u-name" v-model="form.name" required /></FormField>
      <FormField label="Email" for="u-email" required><Input id="u-email" v-model="form.email" type="email" required /></FormField>
      <FormField label="Role" for="u-role"><NativeSelect id="u-role" v-model="form.role" :options="roles" /></FormField>
    </form>
    <template #footer>
      <Button v-if="created" @click="close">Done</Button>
      <template v-else>
        <Button variant="outline" @click="close">Cancel</Button>
        <Button type="submit" form="add-user">Add person</Button>
      </template>
    </template>
  </Dialog>
</template>
