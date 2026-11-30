<script setup lang="ts">
import { Button, confirm, DataTable, Dialog, FormField, formatDate, formatNumber, Input, PageHeader, Textarea } from '@stemic/ui'
import { Plus } from 'lucide-vue-next'
import { reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Group } from '../types'

const router = useRouter()
const groups = useResource(() => api.get<Group[]>('/v1/groups'), [] as Group[])
const editing = ref<Group | null>(null)
const open = ref(false)
const form = reactive({ name: '', description: '' })

function start(group: Group | null) {
  editing.value = group
  form.name = group?.name ?? ''
  form.description = group?.description ?? ''
  open.value = true
}
async function save() {
  const body = { name: form.name.trim(), description: form.description.trim() }
  const done = editing.value
    ? await run(() => api.patch(`/v1/groups/${editing.value!.id}`, body), 'Group saved')
    : await run(() => api.post('/v1/groups', body), 'Group created')
  if (done) {
    open.value = false
    void groups.reload()
  }
}
async function remove(group: Group) {
  if (!(await confirm({ title: `Delete ${group.name}?`, description: 'The contacts in it are kept.', confirmLabel: 'Delete', destructive: true }))) return
  if (await run(() => api.del(`/v1/groups/${group.id}`), 'Group deleted')) void groups.reload()
}
</script>

<template>
  <PageHeader title="Groups" description="Lists of contacts you send to together.">
    <template #actions><Button size="sm" @click="start(null)"><Plus /> New group</Button></template>
  </PageHeader>

  <DataTable
    :columns="[
      { key: 'name', label: 'Name' },
      { key: 'description', label: 'Description' },
      { key: 'members', label: 'Contacts', align: 'right' },
      { key: 'created_at', label: 'Created' },
    ]"
    :rows="groups.data.value"
    :loading="groups.loading.value"
    empty-title="No groups yet"
    empty-description="Groups let you send to many contacts at once."
  >
    <template #cell-name="{ row }">
      <RouterLink :to="{ name: 'contacts', query: { group: (row as Group).id } }" class="font-medium hover:underline">{{ (row as Group).name }}</RouterLink>
    </template>
    <template #cell-members="{ row }">{{ formatNumber((row as Group).members) }}</template>
    <template #cell-created_at="{ row }">{{ formatDate((row as Group).created_at) }}</template>
    <template #actions="{ row }">
      <Button size="sm" variant="ghost" @click="router.push({ name: 'send', query: { group: (row as Group).id } })">Send</Button>
      <Button size="sm" variant="ghost" @click="start(row as Group)">Edit</Button>
      <Button size="sm" variant="ghost" class="text-destructive" @click="remove(row as Group)">Delete</Button>
    </template>
  </DataTable>

  <Dialog v-model:open="open" :title="editing ? 'Edit group' : 'New group'">
    <form id="group-form" class="grid gap-4" @submit.prevent="save">
      <FormField label="Name" for="g-name" required><Input id="g-name" v-model="form.name" required /></FormField>
      <FormField label="Description" for="g-desc"><Textarea id="g-desc" v-model="form.description" rows="3" /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="open = false">Cancel</Button>
      <Button type="submit" form="group-form">Save</Button>
    </template>
  </Dialog>
</template>
