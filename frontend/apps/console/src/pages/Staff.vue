<script setup lang="ts">
import {
  Alert,
  Badge,
  Button,
  confirm,
  DataTable,
  Dialog,
  formatDate,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  toast,
  type Column,
} from '@stemic/ui'
import { Copy, UserPlus } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { Company, StaffMember, StaffRole } from '../types'

/** Stemic's own team: who can use this console, and with what powers. */
const session = useStaffSession()
const staff = useResource(() => api.get<StaffMember[]>('/admin/staff'), [] as StaffMember[])
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const companyName = (id: string) => companies.data.value.find((c) => c.id === id)?.name ?? 'Unknown company'

const ROLES: { value: StaffRole; label: string; text: string }[] = [
  { value: 'owner', label: 'Owner', text: 'Everything, including other owners.' },
  { value: 'sub_admin', label: 'Sub-admin', text: 'Everything except managing owners.' },
  { value: 'account_manager', label: 'Account manager', text: 'Only the companies assigned to them.' },
]
const roleName = (r: string) => ROLES.find((x) => x.value === r)?.label ?? r
/** Owners can create anyone; sub-admins only account managers. */
const creatableRoles = computed(() => (session.isOwner ? ROLES : ROLES.filter((r) => r.value === 'account_manager')))

// ---- Add ----
const addOpen = ref(false)
const form = reactive({ name: '', email: '', role: 'account_manager' as string })
const created = ref<{ email: string; temporary_password: string; two_factor_enrolment_code: string } | null>(null)
async function add() {
  const result = await run(() =>
    api.post<{ email: string; temporary_password: string; two_factor_enrolment_code: string }>('/admin/staff', {
      name: form.name.trim(),
      email: form.email.trim(),
      role: form.role,
    }),
  )
  if (result) {
    created.value = result
    void staff.reload()
  }
}
function closeAdd() {
  addOpen.value = false
  created.value = null
  Object.assign(form, { name: '', email: '', role: 'account_manager' })
}
async function copy(text: string) {
  await navigator.clipboard.writeText(text)
  toast.success('Copied')
}

// ---- Change ----
const isMe = (s: StaffMember) => s.id === session.me?.id
async function setRole(s: StaffMember, role: string) {
  if (role === s.role) return
  if (await run(() => api.patch(`/admin/staff/${s.id}`, { role }), `${s.name} is now ${roleName(role)}`)) void staff.reload()
}
async function setActive(s: StaffMember, active: boolean) {
  if (!active && !(await confirm({ title: `Deactivate ${s.name}?`, description: "They're signed out at once and can't sign in again until reactivated.", confirmLabel: 'Deactivate', destructive: true }))) return
  if (await run(() => api.patch(`/admin/staff/${s.id}`, { is_active: active }), active ? 'Reactivated' : 'Deactivated')) void staff.reload()
}
async function resetTwoFactor(s: StaffMember) {
  if (!(await confirm({ title: `Reset ${s.name}'s two-factor login?`, description: 'For a lost or new phone. They must set it up again at their next sign-in.', confirmLabel: 'Reset' }))) return
  if (await run(() => api.patch(`/admin/staff/${s.id}`, { reset_two_factor: true }), 'Two-factor login reset')) void staff.reload()
}

// ---- Companies an account manager looks after ----
const assigning = ref<StaffMember | null>(null)
const assignTo = ref('')
const unassigned = computed(() =>
  companies.data.value.filter((c) => !assigning.value?.client_ids.includes(c.id)).map((c) => ({ value: c.id, label: c.name })),
)
async function assign() {
  const s = assigning.value
  if (!s || !assignTo.value) return
  if (await run(() => api.put(`/admin/staff/${s.id}/clients/${assignTo.value}`), 'Assigned')) {
    assignTo.value = ''
    await staff.reload()
    assigning.value = staff.data.value.find((x) => x.id === s.id) ?? null
  }
}
async function unassign(clientId: string) {
  const s = assigning.value
  if (!s) return
  if (await run(() => api.del(`/admin/staff/${s.id}/clients/${clientId}`), 'Removed')) {
    await staff.reload()
    assigning.value = staff.data.value.find((x) => x.id === s.id) ?? null
  }
}

const columns: Column[] = [
  { key: 'name', label: 'Name' },
  { key: 'role', label: 'Role' },
  { key: 'two_factor_enabled', label: 'Two-factor' },
  { key: 'client_ids', label: 'Companies' },
  { key: 'is_active', label: 'Status' },
  { key: 'created_at', label: 'Added' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="Staff" description="Who can use this console. Every action they take is in the audit log.">
    <template #actions><Button size="sm" @click="addOpen = true"><UserPlus /> Add staff member</Button></template>
  </PageHeader>

  <Alert v-if="staff.error.value" variant="destructive">{{ staff.error.value }}</Alert>
  <DataTable v-else :columns="columns" :rows="staff.data.value" :loading="staff.loading.value" empty-title="No staff">
    <template #cell-name="{ row }">
      <span class="font-medium">{{ (row as StaffMember).name }}</span><Badge v-if="isMe(row as StaffMember)" variant="secondary" class="ml-1">you</Badge>
      <div class="text-muted-foreground text-xs">{{ (row as StaffMember).email }}</div>
    </template>
    <template #cell-role="{ row }">
      <NativeSelect
        v-if="!isMe(row as StaffMember) && (session.isOwner || (row as StaffMember).role === 'account_manager')"
        size="sm"
        class="w-40"
        :model-value="(row as StaffMember).role"
        :options="creatableRoles.map((r) => ({ value: r.value, label: r.label }))"
        :aria-label="`Role for ${(row as StaffMember).name}`"
        @update:model-value="(v) => v && setRole(row as StaffMember, v)"
      />
      <span v-else>{{ roleName((row as StaffMember).role) }}</span>
    </template>
    <template #cell-two_factor_enabled="{ row }">
      <Badge :variant="(row as StaffMember).two_factor_enabled ? 'success' : 'warning'">{{ (row as StaffMember).two_factor_enabled ? 'On' : 'Off' }}</Badge>
    </template>
    <template #cell-client_ids="{ row }">
      <template v-if="(row as StaffMember).role === 'account_manager'">
        <Button size="xs" variant="outline" @click="assigning = row as StaffMember">{{ (row as StaffMember).client_ids.length }} assigned</Button>
      </template>
      <span v-else class="text-muted-foreground">All</span>
    </template>
    <template #cell-is_active="{ row }">
      <Badge :variant="(row as StaffMember).is_active ? 'success' : 'secondary'">{{ (row as StaffMember).is_active ? 'Active' : 'Deactivated' }}</Badge>
    </template>
    <template #cell-created_at="{ row }">{{ formatDate((row as StaffMember).created_at) }}</template>
    <template #cell-actions="{ row }">
      <div v-if="!isMe(row as StaffMember)" class="flex justify-end gap-1">
        <Button v-if="(row as StaffMember).two_factor_enabled" size="sm" variant="ghost" @click="resetTwoFactor(row as StaffMember)">Reset 2FA</Button>
        <Button v-if="(row as StaffMember).is_active" size="sm" variant="ghost" class="text-destructive" @click="setActive(row as StaffMember, false)">Deactivate</Button>
        <Button v-else size="sm" variant="ghost" @click="setActive(row as StaffMember, true)">Reactivate</Button>
      </div>
    </template>
  </DataTable>

  <Dialog :open="addOpen" :title="created ? 'Staff member added' : 'Add a staff member'" @update:open="(v) => (v ? (addOpen = true) : closeAdd())">
    <div v-if="created" class="grid gap-3 text-sm">
      <p>Send these to <strong>{{ created.email }}</strong> by <strong>two different routes</strong> (for example, the password by email and the code by phone). Neither is shown again.</p>
      <p class="text-muted-foreground text-xs font-medium">Temporary password</p>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono">
        <span class="flex-1 break-all">{{ created.temporary_password }}</span>
        <Button size="icon-sm" variant="ghost" aria-label="Copy password" @click="copy(created.temporary_password)"><Copy /></Button>
      </div>
      <p class="text-muted-foreground text-xs font-medium">Two-factor enrolment code</p>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono">
        <span class="flex-1 break-all">{{ created.two_factor_enrolment_code }}</span>
        <Button size="icon-sm" variant="ghost" aria-label="Copy enrolment code" @click="copy(created.two_factor_enrolment_code)"><Copy /></Button>
      </div>
      <p class="text-muted-foreground">They sign in, choose a password, then enter the code under Your account to set up two-factor login.</p>
    </div>
    <form v-else id="staff-form" class="grid gap-4" @submit.prevent="add">
      <FormField label="Name" for="st-name" required><Input id="st-name" v-model="form.name" required /></FormField>
      <FormField label="Email" for="st-email" required><Input id="st-email" v-model="form.email" type="email" required /></FormField>
      <FormField label="Role" for="st-role" :hint="ROLES.find((r) => r.value === form.role)?.text">
        <NativeSelect id="st-role" v-model="form.role" :options="creatableRoles.map((r) => ({ value: r.value, label: r.label }))" />
      </FormField>
    </form>
    <template #footer>
      <Button v-if="created" @click="closeAdd">Done</Button>
      <template v-else>
        <Button variant="outline" @click="closeAdd">Cancel</Button>
        <Button type="submit" form="staff-form">Add</Button>
      </template>
    </template>
  </Dialog>

  <Dialog :open="!!assigning" :title="`Companies for ${assigning?.name ?? ''}`" description="An account manager sees and manages only these companies." @update:open="(v) => !v && (assigning = null)">
    <div class="grid gap-3">
      <div v-for="id in assigning?.client_ids ?? []" :key="id" class="flex items-center justify-between rounded-md border px-3 py-2 text-sm">
        <span>{{ companyName(id) }}</span>
        <Button size="xs" variant="ghost" class="text-destructive" @click="unassign(id)">Remove</Button>
      </div>
      <p v-if="!assigning?.client_ids.length" class="text-muted-foreground text-sm">None yet.</p>
      <form class="flex items-end gap-2" @submit.prevent="assign">
        <FormField label="Add a company" for="as-company" class="flex-1">
          <NativeSelect id="as-company" v-model="assignTo" :options="unassigned" placeholder="Choose a company" />
        </FormField>
        <Button type="submit" size="sm" :disabled="!assignTo" class="mb-0.5">Assign</Button>
      </form>
    </div>
    <template #footer><Button variant="outline" @click="assigning = null">Done</Button></template>
  </Dialog>
</template>
