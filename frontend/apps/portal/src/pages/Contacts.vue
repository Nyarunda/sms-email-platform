<script setup lang="ts">
import {
  Alert,
  Badge,
  Button,
  Card,
  CardContent,
  confirm,
  DataTable,
  Dialog,
  FormField,
  formatDate,
  formatNumber,
  Input,
  NativeSelect,
  PageHeader,
  Textarea,
  type Column,
} from '@stemic/ui'
import { Plus, Search, Upload } from 'lucide-vue-next'
import { reactive, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { parseCsv } from '../csv'
import type { Contact, ContactPage, Group } from '../types'

const route = useRoute()
const search = ref('')
const groupId = ref(typeof route.query.group === 'string' ? route.query.group : '')
const offset = ref(0)
const pageSize = 50

const contacts = useResource(
  () => api.get<ContactPage>('/v1/contacts', { search: search.value.trim(), group_id: groupId.value, limit: pageSize, offset: offset.value }),
  { total: 0, contacts: [] } as ContactPage,
)
const groups = useResource(() => api.get<Group[]>('/v1/groups'), [] as Group[])

function find() {
  offset.value = 0
  void contacts.reload()
}

const adding = ref(false)
const newContact = reactive({ name: '', phone: '', email: '', group: '' })
async function add() {
  const body: Record<string, unknown> = {}
  if (newContact.name.trim()) body.name = newContact.name.trim()
  if (newContact.phone.trim()) body.phone = newContact.phone.trim()
  if (newContact.email.trim()) body.email = newContact.email.trim()
  if (newContact.group) body.group_ids = [newContact.group]
  if (await run(() => api.post('/v1/contacts', body), 'Contact added')) {
    adding.value = false
    Object.assign(newContact, { name: '', phone: '', email: '', group: '' })
    void contacts.reload()
  }
}

const importing = ref(false)
const csv = ref('')
const importGroup = ref('')
interface ImportResult {
  created: number
  updated: number
  invalid: number
  /** Up to 100, numbered from the first row under the header. */
  invalid_rows: { row: number; reason: string }[]
}
const problems = ref<ImportResult | null>(null)
watch(importing, (open) => {
  if (!open) problems.value = null
})

async function importContacts() {
  const rows = parseCsv(csv.value)
  if (!rows.length) return
  problems.value = null
  const result = await run(
    () => api.post<ImportResult>('/v1/contacts/import', { contacts: rows, group_id: importGroup.value || undefined }),
    (r) => `${formatNumber(r.created)} added, ${formatNumber(r.updated)} updated${r.invalid ? `, ${formatNumber(r.invalid)} skipped` : ''}`,
  )
  if (result) {
    void contacts.reload()
    csv.value = ''
    // Keep the window open to show which rows were skipped and why.
    if (result.invalid > 0) {
      problems.value = result
      return
    }
    importing.value = false
  }
}
async function readFile(event: Event) {
  const file = (event.target as HTMLInputElement).files?.[0]
  if (file) csv.value = await file.text()
}

async function toggleOptOut(contact: Contact) {
  if (await run(() => api.patch(`/v1/contacts/${contact.id}`, { opted_out: !contact.opted_out }), contact.opted_out ? 'Opted back in' : 'Opted out')) {
    void contacts.reload()
  }
}
async function remove(contact: Contact) {
  if (!(await confirm({ title: `Delete ${contact.name || contact.phone || contact.email}?`, description: 'This removes the contact from every group.', confirmLabel: 'Delete', destructive: true }))) return
  if (await run(() => api.del(`/v1/contacts/${contact.id}`), 'Contact deleted')) void contacts.reload()
}

const columns: Column[] = [
  { key: 'name', label: 'Name' },
  { key: 'phone', label: 'Phone' },
  { key: 'email', label: 'Email' },
  { key: 'opted_out', label: 'Status' },
  { key: 'created_at', label: 'Added' },
]
</script>

<template>
  <PageHeader title="Contacts" :description="`${formatNumber(contacts.data.value.total)} ${contacts.data.value.total === 1 ? 'person' : 'people'} you can message.`">
    <template #actions>
      <Button size="sm" variant="outline" @click="importing = true"><Upload /> Import CSV</Button>
      <Button size="sm" @click="adding = true"><Plus /> Add contact</Button>
    </template>
  </PageHeader>

  <Card class="mb-4 py-4">
    <CardContent>
      <form class="flex flex-wrap gap-3" @submit.prevent="find">
        <Input v-model="search" placeholder="Search name, phone or email" class="max-w-sm" aria-label="Search" />
        <NativeSelect
          v-model="groupId"
          class="w-48"
          aria-label="Group"
          placeholder="All groups"
          :options="groups.data.value.map((g) => ({ value: g.id, label: g.name }))"
        />
        <Button type="submit" variant="secondary"><Search /> Search</Button>
      </form>
    </CardContent>
  </Card>

  <DataTable :columns="columns" :rows="contacts.data.value.contacts" :loading="contacts.loading.value" empty-title="No contacts yet" empty-description="Add people one at a time or import a CSV file.">
    <template #cell-opted_out="{ row }">
      <Badge :variant="(row as Contact).opted_out ? 'destructive' : 'success'">{{ (row as Contact).opted_out ? 'Opted out' : 'Subscribed' }}</Badge>
    </template>
    <template #cell-created_at="{ row }">{{ formatDate((row as Contact).created_at) }}</template>
    <template #actions="{ row }">
      <Button size="sm" variant="ghost" @click="toggleOptOut(row as Contact)">{{ (row as Contact).opted_out ? 'Opt in' : 'Opt out' }}</Button>
      <Button size="sm" variant="ghost" class="text-destructive" @click="remove(row as Contact)">Delete</Button>
    </template>
  </DataTable>

  <div v-if="contacts.data.value.total > pageSize" class="mt-4 flex items-center justify-end gap-2 text-sm">
    <span class="text-muted-foreground">
      {{ offset + 1 }}–{{ Math.min(offset + pageSize, contacts.data.value.total) }} of {{ formatNumber(contacts.data.value.total) }}
    </span>
    <Button size="sm" variant="outline" :disabled="offset === 0" @click="(offset = Math.max(0, offset - pageSize)), contacts.reload()">Previous</Button>
    <Button size="sm" variant="outline" :disabled="offset + pageSize >= contacts.data.value.total" @click="(offset += pageSize), contacts.reload()">Next</Button>
  </div>

  <Dialog v-model:open="adding" title="Add a contact" description="A phone number, an email address, or both.">
    <form id="add-contact" class="grid gap-4" @submit.prevent="add">
      <FormField label="Name" for="c-name"><Input id="c-name" v-model="newContact.name" /></FormField>
      <FormField label="Phone" for="c-phone" hint="e.g. 0712345678 or +254712345678"><Input id="c-phone" v-model="newContact.phone" type="tel" /></FormField>
      <FormField label="Email" for="c-email"><Input id="c-email" v-model="newContact.email" type="email" /></FormField>
      <FormField v-if="groups.data.value.length" label="Group" for="c-group">
        <NativeSelect id="c-group" v-model="newContact.group" placeholder="None" :options="groups.data.value.map((g) => ({ value: g.id, label: g.name }))" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="adding = false">Cancel</Button>
      <Button type="submit" form="add-contact">Add contact</Button>
    </template>
  </Dialog>

  <Dialog v-model:open="importing" title="Import contacts" description="A CSV with a header row: name, phone, email. Other columns become personalisation fields.">
    <div class="grid gap-4">
      <Input type="file" accept=".csv,text/csv" aria-label="CSV file" @change="readFile" />
      <Textarea v-model="csv" rows="8" placeholder="name,phone,email,first_name&#10;Jane Wanjiku,+254712345678,jane@example.com,Jane" aria-label="CSV text" />
      <Alert v-if="problems" variant="warning">
        <div class="grid gap-1">
          <span class="font-medium">{{ formatNumber(problems.invalid) }} row{{ problems.invalid === 1 ? ' was' : 's were' }} skipped. Fix {{ problems.invalid === 1 ? 'it' : 'them' }} and import again:</span>
          <ul class="text-foreground list-disc pl-5 text-xs">
            <li v-for="p in problems.invalid_rows" :key="p.row">Row {{ p.row }}: {{ p.reason }}</li>
          </ul>
        </div>
      </Alert>
      <FormField v-if="groups.data.value.length" label="Add them to a group" for="i-group">
        <NativeSelect id="i-group" v-model="importGroup" placeholder="None" :options="groups.data.value.map((g) => ({ value: g.id, label: g.name }))" />
      </FormField>
    </div>
    <template #footer>
      <Button variant="outline" @click="importing = false">Cancel</Button>
      <Button :disabled="!csv.trim()" @click="importContacts">Import {{ parseCsv(csv).length || '' }} contacts</Button>
    </template>
  </Dialog>
</template>
