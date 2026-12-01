<script setup lang="ts">
import { Alert, Badge, Button, confirm, DataTable, Dialog, formatDate, formatNumber, FormField, Input, NativeSelect, PageHeader, Textarea, type Column } from '@stemic/ui'
import { Plus, Trash2 } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Group, InboundNumberOption, Keyword } from '../types'

/**
 * Keywords: "Text JOIN to 22384". When someone texts a keyword they can get
 * an automatic reply and be added to a group. STOP always opts them out.
 */
const router = useRouter()
const keywords = useResource(() => api.get<Keyword[]>('/v1/keywords'), [] as Keyword[])
const numbers = useResource(() => api.get<InboundNumberOption[]>('/v1/inbound-numbers'), [] as InboundNumberOption[])
const groups = useResource(() => api.get<Group[]>('/v1/groups'), [] as Group[])
const groupName = (id: string | null) => (id ? (groups.data.value.find((g) => g.id === id)?.name ?? 'a group') : null)
const numberOptions = computed(() =>
  numbers.data.value.map((n) => ({ value: n.number, label: `${n.number} (${n.dedicated ? 'yours' : 'shared shortcode'})` })),
)
const groupOptions = computed(() => [{ value: '', label: "Don't add them to a group" }, ...groups.data.value.map((g) => ({ value: g.id, label: g.name }))])

const open = ref(false)
const form = reactive({ number: '', keyword: '', autoReply: '', groupId: '' })
function add() {
  Object.assign(form, { number: numbers.data.value[0]?.number ?? '', keyword: '', autoReply: '', groupId: '' })
  open.value = true
}
async function save() {
  const body: Record<string, string> = { number: form.number, keyword: form.keyword.trim() }
  if (form.autoReply.trim()) body.auto_reply = form.autoReply.trim()
  if (form.groupId) body.subscribe_group_id = form.groupId
  if (await run(() => api.post('/v1/keywords', body), 'Keyword created')) {
    open.value = false
    void keywords.reload()
  }
}
async function remove(k: Keyword) {
  if (!(await confirm({ title: `Delete ${k.keyword}?`, description: 'Messages already received stay in the inbox. New ones with this keyword will no longer reach you.', confirmLabel: 'Delete', destructive: true }))) return
  if (await run(() => api.del(`/v1/keywords/${k.id}`), 'Keyword deleted')) void keywords.reload()
}

const columns: Column[] = [
  { key: 'keyword', label: 'Keyword' },
  { key: 'auto_reply', label: 'Automatic reply' },
  { key: 'subscribe_group_id', label: 'Adds them to' },
  { key: 'messages', label: 'Messages', align: 'right' },
  { key: 'created_at', label: 'Created' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="Keywords" description='"Text JOIN to 22384": people text a word to your number to sign up or ask for something.'>
    <template #actions>
      <Button size="sm" :disabled="!numbers.data.value.length" @click="add"><Plus /> New keyword</Button>
    </template>
  </PageHeader>

  <Alert v-if="!numbers.loading.value && !numbers.data.value.length" variant="warning" class="mb-4">
    You don't have a number people can text yet. Contact Stemic support to get a shortcode or your own number.
  </Alert>
  <Alert v-if="keywords.error.value" variant="destructive">{{ keywords.error.value }}</Alert>
  <DataTable v-else :columns="columns" :rows="keywords.data.value" :loading="keywords.loading.value" empty-title="No keywords yet" empty-description="Create one, then advertise it: 'Text JOIN to 22384'.">
    <template #cell-keyword="{ row }">
      <span class="font-mono font-medium">{{ (row as Keyword).keyword }}</span>
      <div class="text-muted-foreground text-xs">to {{ (row as Keyword).number }}</div>
    </template>
    <template #cell-auto_reply="{ row }">
      <span v-if="(row as Keyword).auto_reply" class="line-clamp-2 max-w-md text-sm">{{ (row as Keyword).auto_reply }}</span>
      <span v-else class="text-muted-foreground">None</span>
    </template>
    <template #cell-subscribe_group_id="{ row }">
      <Badge v-if="(row as Keyword).subscribe_group_id" variant="secondary">{{ groupName((row as Keyword).subscribe_group_id) }}</Badge>
      <span v-else class="text-muted-foreground">—</span>
    </template>
    <template #cell-messages="{ row }">
      <button type="button" class="hover:underline" @click="router.push({ name: 'inbox' })">{{ formatNumber((row as Keyword).messages) }}</button>
    </template>
    <template #cell-created_at="{ row }">{{ formatDate((row as Keyword).created_at) }}</template>
    <template #cell-actions="{ row }">
      <Button size="icon-sm" variant="ghost" :aria-label="`Delete ${(row as Keyword).keyword}`" @click="remove(row as Keyword)"><Trash2 /></Button>
    </template>
  </DataTable>
  <p class="text-muted-foreground mt-3 text-xs">STOP, UNSUBSCRIBE and similar always opt the person out of your messages, whatever keywords you set.</p>

  <Dialog v-model:open="open" title="New keyword">
    <form id="keyword-form" class="grid gap-4" @submit.prevent="save">
      <FormField label="Number" for="k-number"><NativeSelect id="k-number" v-model="form.number" :options="numberOptions" /></FormField>
      <FormField label="Keyword" for="k-word" required hint="2-20 letters or digits. Not case-sensitive.">
        <Input id="k-word" v-model="form.keyword" required maxlength="20" class="font-mono uppercase" placeholder="JOIN" />
      </FormField>
      <FormField label="Automatic reply" for="k-reply" hint="Optional. Charged like any SMS.">
        <Textarea id="k-reply" v-model="form.autoReply" rows="3" maxlength="459" placeholder="Thanks for joining! You'll get our offers every Friday." />
      </FormField>
      <FormField label="Add them to a group" for="k-group"><NativeSelect id="k-group" v-model="form.groupId" :options="groupOptions" /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="open = false">Cancel</Button>
      <Button type="submit" form="keyword-form">Create keyword</Button>
    </template>
  </Dialog>
</template>
