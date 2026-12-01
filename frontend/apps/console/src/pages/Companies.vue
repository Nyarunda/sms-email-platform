<script setup lang="ts">
import { Badge, Button, DataTable, Dialog, formatDate, formatNumber, FormField, Input, PageHeader, toast } from '@stemic/ui'
import { Copy, Plus } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useStaffSession } from '../stores/session'
import type { Company } from '../types'

const router = useRouter()
const session = useStaffSession()
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const search = ref('')
const shown = computed(() => {
  const q = search.value.trim().toLowerCase()
  return q
    ? companies.data.value.filter((c) => `${c.name} ${c.contact_email} ${c.account_number ?? ''}`.toLowerCase().includes(q))
    : companies.data.value
})
const count = computed(() => companies.data.value.length)

// ---- New company (signed up by staff, e.g. after a sales call) ----
const open = ref(false)
const form = reactive({ name: '', contactEmail: '', ownerName: '', ownerEmail: '', senderId: '' })
const created = ref<{ id: string; name: string; owner: { email: string; temporary_password: string } } | null>(null)
async function create() {
  const body: Record<string, string> = {
    name: form.name.trim(),
    contact_email: form.contactEmail.trim(),
    owner_name: form.ownerName.trim(),
    owner_email: form.ownerEmail.trim() || form.contactEmail.trim(),
  }
  if (form.senderId.trim()) body.sender_id = form.senderId.trim()
  const result = await run(() => api.post<NonNullable<typeof created.value>>('/admin/clients', body))
  if (result) {
    created.value = result
    void companies.reload()
  }
}
function close() {
  open.value = false
  created.value = null
  Object.assign(form, { name: '', contactEmail: '', ownerName: '', ownerEmail: '', senderId: '' })
}
async function copy(text: string) {
  await navigator.clipboard.writeText(text)
  toast.success('Copied')
}
</script>

<template>
  <PageHeader title="Companies" :description="`${formatNumber(count)} ${count === 1 ? 'customer' : 'customers'}.`">
    <template #actions>
      <Input v-model="search" placeholder="Search name, email or account" class="w-64" aria-label="Search companies" />
      <Button v-if="session.isSenior" size="sm" @click="open = true"><Plus /> New company</Button>
    </template>
  </PageHeader>
  <DataTable
    :columns="[
      { key: 'name', label: 'Company' },
      { key: 'account_number', label: 'Account' },
      { key: 'sms_credits', label: 'SMS credits', align: 'right' },
      { key: 'email_credits', label: 'Email credits', align: 'right' },
      { key: 'whatsapp_credits', label: 'WhatsApp', align: 'right' },
      { key: 'is_active', label: 'Status' },
      { key: 'created_at', label: 'Joined' },
    ]"
    :rows="shown"
    :loading="companies.loading.value"
    empty-title="No companies match"
  >
    <template #cell-name="{ row }">
      <RouterLink :to="{ name: 'company', params: { id: (row as Company).id } }" class="font-medium hover:underline">{{ (row as Company).name }}</RouterLink>
      <div class="text-muted-foreground text-xs">{{ (row as Company).contact_email }}</div>
    </template>
    <template #cell-account_number="{ row }"><span class="font-mono text-xs">{{ (row as Company).account_number }}</span></template>
    <template #cell-sms_credits="{ row }">{{ formatNumber((row as Company).sms_credits) }}</template>
    <template #cell-email_credits="{ row }">{{ formatNumber((row as Company).email_credits) }}</template>
    <template #cell-whatsapp_credits="{ row }">{{ formatNumber((row as Company).whatsapp_credits ?? 0) }}</template>
    <template #cell-is_active="{ row }"><Badge :variant="(row as Company).is_active ? 'success' : 'destructive'">{{ (row as Company).is_active ? 'Active' : 'Suspended' }}</Badge></template>
    <template #cell-created_at="{ row }">{{ formatDate((row as Company).created_at) }}</template>
  </DataTable>

  <Dialog :open="open" :title="created ? 'Company created' : 'New company'" :description="created ? undefined : 'Their owner gets a temporary password and chooses their own at first sign-in.'" @update:open="(v) => (v ? (open = true) : close())">
    <div v-if="created" class="grid gap-3 text-sm">
      <p>Give <strong>{{ created.owner.email }}</strong> this temporary password privately.</p>
      <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono">
        <span class="flex-1 break-all">{{ created.owner.temporary_password }}</span>
        <Button size="icon-sm" variant="ghost" aria-label="Copy password" @click="copy(created.owner.temporary_password)"><Copy /></Button>
      </div>
      <p class="text-muted-foreground">It won't be shown again.</p>
    </div>
    <form v-else id="company-form" class="grid gap-4" @submit.prevent="create">
      <FormField label="Company name" for="c-name" required><Input id="c-name" v-model="form.name" required /></FormField>
      <FormField label="Contact email" for="c-email" required hint="Low-balance alerts and receipts go here."><Input id="c-email" v-model="form.contactEmail" type="email" required /></FormField>
      <div class="grid grid-cols-2 gap-3">
        <FormField label="Owner's name" for="c-owner" required><Input id="c-owner" v-model="form.ownerName" required /></FormField>
        <FormField label="Owner's email" for="c-owner-email" hint="Empty: the contact email."><Input id="c-owner-email" v-model="form.ownerEmail" type="email" /></FormField>
      </div>
      <FormField label="Sender ID" for="c-sender" hint="Optional, up to 11 letters or digits."><Input id="c-sender" v-model="form.senderId" maxlength="11" /></FormField>
    </form>
    <template #footer>
      <template v-if="created">
        <Button variant="outline" @click="close">Done</Button>
        <Button @click="router.push({ name: 'company', params: { id: created.id } })">Open company</Button>
      </template>
      <template v-else>
        <Button variant="outline" @click="close">Cancel</Button>
        <Button type="submit" form="company-form">Create company</Button>
      </template>
    </template>
  </Dialog>
</template>
