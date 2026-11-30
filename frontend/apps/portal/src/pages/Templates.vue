<script setup lang="ts">
import { Badge, Button, confirm, DataTable, Dialog, FormField, formatDate, Input, NativeSelect, PageHeader, Textarea } from '@stemic/ui'
import { Plus } from 'lucide-vue-next'
import { reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Template } from '../types'

const templates = useResource(() => api.get<Template[]>('/v1/templates'), [] as Template[])
const editing = ref<Template | null>(null)
const open = ref(false)
const form = reactive({ name: '', channel: 'sms', subject: '', body: '', html: '' })

function start(template: Template | null) {
  editing.value = template
  Object.assign(form, {
    name: template?.name ?? '',
    channel: template?.channel ?? 'sms',
    subject: template?.subject ?? '',
    body: template?.body ?? '',
    html: template?.body_html ?? '',
  })
  open.value = true
}
async function save() {
  const email = form.channel === 'email'
  const body: Record<string, unknown> = { name: form.name.trim(), body: form.body }
  if (email && form.subject.trim()) body.subject = form.subject.trim()
  if (email && form.html.trim()) body.html = form.html
  const done = editing.value
    ? await run(() => api.patch(`/v1/templates/${editing.value!.id}`, body), 'Template saved')
    : await run(() => api.post('/v1/templates', { ...body, channel: form.channel }), 'Template created')
  if (done) {
    open.value = false
    void templates.reload()
  }
}
async function remove(template: Template) {
  if (!(await confirm({ title: `Delete ${template.name}?`, confirmLabel: 'Delete', destructive: true }))) return
  if (await run(() => api.del(`/v1/templates/${template.id}`), 'Template deleted')) void templates.reload()
}
</script>

<template>
  <PageHeader title="Templates" description="Messages you send often, with {{placeholders}} filled from each contact.">
    <template #actions><Button size="sm" @click="start(null)"><Plus /> New template</Button></template>
  </PageHeader>

  <DataTable
    :columns="[
      { key: 'name', label: 'Name' },
      { key: 'channel', label: 'Channel' },
      { key: 'body', label: 'Message' },
      { key: 'updated_at', label: 'Updated' },
    ]"
    :rows="templates.data.value"
    :loading="templates.loading.value"
    empty-title="No templates yet"
  >
    <template #cell-channel="{ row }"><Badge variant="outline" class="uppercase">{{ (row as Template).channel }}</Badge></template>
    <template #cell-body="{ row }"><span class="text-muted-foreground line-clamp-2 max-w-md">{{ (row as Template).subject ? `${(row as Template).subject} — ` : '' }}{{ (row as Template).body }}</span></template>
    <template #cell-updated_at="{ row }">{{ formatDate((row as Template).updated_at) }}</template>
    <template #actions="{ row }">
      <Button size="sm" variant="ghost" @click="start(row as Template)">Edit</Button>
      <Button size="sm" variant="ghost" class="text-destructive" @click="remove(row as Template)">Delete</Button>
    </template>
  </DataTable>

  <Dialog v-model:open="open" :title="editing ? 'Edit template' : 'New template'" class="sm:max-w-2xl">
    <form id="template-form" class="grid gap-4" @submit.prevent="save">
      <div class="grid gap-4 sm:grid-cols-2">
        <FormField label="Name" for="t-name" required><Input id="t-name" v-model="form.name" required /></FormField>
        <FormField label="Channel" for="t-channel">
          <NativeSelect
            id="t-channel"
            v-model="form.channel"
            :options="[
              { value: 'sms', label: 'SMS' },
              { value: 'email', label: 'Email' },
            ]"
            :class="editing ? 'pointer-events-none opacity-60' : ''"
          />
        </FormField>
      </div>
      <FormField v-if="form.channel === 'email'" label="Subject" for="t-subject"><Input id="t-subject" v-model="form.subject" /></FormField>
      <FormField label="Message" for="t-body" hint="e.g. Hi {{first_name}}, your order {{order}} is ready." required>
        <Textarea id="t-body" v-model="form.body" rows="5" required />
      </FormField>
      <FormField v-if="form.channel === 'email'" label="HTML (optional)" for="t-html"><Textarea id="t-html" v-model="form.html" rows="5" /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="open = false">Cancel</Button>
      <Button type="submit" form="template-form">Save</Button>
    </template>
  </Dialog>
</template>
