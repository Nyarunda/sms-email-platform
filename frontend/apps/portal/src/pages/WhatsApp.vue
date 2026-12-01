<script setup lang="ts">
import {
  Alert,
  ApiError,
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
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
  Textarea,
  toast,
  type Column,
} from '@stemic/ui'
import { Plus, RefreshCw, Send } from 'lucide-vue-next'
import { computed, reactive, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Account, ContactPage, Group, SendResult, WhatsappTemplate } from '../types'

/**
 * WhatsApp Business. Messages to people go out as templates Meta has
 * approved (with your own values filled in); replies show in the Inbox.
 */
const route = useRoute()
const router = useRouter()
const session = useSession()
const tab = ref(route.query.tab === 'templates' ? 'templates' : 'send')
watch(tab, (t) => void router.replace({ query: t === 'templates' ? { tab: t } : {} }))
const templates = useResource(() => api.get<WhatsappTemplate[]>('/v1/whatsapp/templates'), [] as WhatsappTemplate[])
const account = useResource(() => api.get<Account>('/v1/account'), null as Account | null)
const groups = useResource(() => api.get<Group[]>('/v1/groups'), [] as Group[])
const approved = computed(() => templates.data.value.filter((t) => t.status === 'approved'))
const categoryName: Record<string, string> = { marketing: 'Marketing', utility: 'Updates (utility)', authentication: 'Login codes' }

// ---- Send ----
const send = reactive({ templateId: '', to: '', params: [] as string[] })
const template = computed(() => approved.value.find((t) => t.id === send.templateId))
watch(template, (t) => (send.params = Array.from({ length: t?.param_count ?? 0 }, (_, i) => send.params[i] ?? '')))
/** The message as people will see it. */
const preview = computed(() => template.value?.body.replace(/\{\{(\d+)\}\}/g, (_, n) => send.params[Number(n) - 1]?.trim() || `{{${n}}}`) ?? '')
const recipients = computed(() => send.to.split(/[\n,;]+/).map((r) => r.trim()).filter(Boolean))
const sendBusy = ref(false)
const sendError = ref<string | null>(null)
/** Credits short of what the last send needed. */
const missing = ref(0)
async function sendNow() {
  sendError.value = null
  missing.value = 0
  if (!template.value) return void (sendError.value = 'Choose an approved template.')
  if (!recipients.value.length) return void (sendError.value = 'Add at least one WhatsApp number.')
  if (send.params.some((p) => !p.trim())) return void (sendError.value = 'Fill in every value.')
  sendBusy.value = true
  try {
    const result = await api.post<SendResult>(
      '/v1/whatsapp',
      { to: recipients.value, template_id: send.templateId, params: send.params.map((p) => p.trim()) },
      { 'Idempotency-Key': crypto.randomUUID() },
    )
    toast.success(`Sending to ${formatNumber(recipients.value.length)} ${recipients.value.length === 1 ? 'person' : 'people'}`)
    if (result.batch_id) await router.push({ name: 'batch', params: { id: result.batch_id } })
  } catch (err) {
    sendError.value = err instanceof Error ? err.message : String(err)
    const b = err instanceof ApiError ? (err.body as { needed?: number; available?: number } | null) : null
    if (err instanceof ApiError && err.status === 402 && typeof b?.needed === 'number') {
      missing.value = Math.max(b.needed - (b.available ?? 0), 1)
      sendError.value = `Not enough WhatsApp credits: this needs ${formatNumber(b.needed)} and you have ${formatNumber(b.available ?? 0)}.`
    }
  } finally {
    sendBusy.value = false
  }
}
async function addGroup(id: string) {
  if (!id) return
  const members = await run(() => api.get<ContactPage>('/v1/contacts', { group_id: id, limit: 200 }))
  if (!members) return
  const phones = members.contacts.map((c) => c.phone).filter((p): p is string => !!p)
  send.to = [...new Set([...recipients.value, ...phones])].join('\n')
  if (members.total > members.contacts.length) toast.warning(`Added the first ${formatNumber(members.contacts.length)} of ${formatNumber(members.total)} members`)
  else toast.success(`Added ${formatNumber(phones.length)} numbers from the group`)
}

// ---- Templates ----
const createOpen = ref(false)
const form = reactive({ name: '', language: 'en', category: 'utility', body: '', examples: [] as string[] })
const placeholderCount = computed(() => {
  const found = [...form.body.matchAll(/\{\{(\d+)\}\}/g)].map((m) => Number(m[1]))
  return found.length ? Math.max(...found) : 0
})
watch(placeholderCount, (n) => (form.examples = Array.from({ length: n }, (_, i) => form.examples[i] ?? '')))
async function createTemplate() {
  const body = { name: form.name.trim().toLowerCase(), language: form.language.trim(), category: form.category, body: form.body.trim(), examples: form.examples.map((e) => e.trim()) }
  if (await run(() => api.post('/v1/whatsapp/templates', body), 'Sent to Meta for review. It usually takes minutes to a day.')) {
    createOpen.value = false
    Object.assign(form, { name: '', language: 'en', category: 'utility', body: '', examples: [] })
    void templates.reload()
  }
}
async function refresh(t: WhatsappTemplate) {
  if (await run(() => api.post(`/v1/whatsapp/templates/${t.id}/refresh`), 'Status updated')) void templates.reload()
}
const statusVariant = (s: string) => (s === 'approved' ? 'success' : s === 'pending' ? 'warning' : 'destructive')
const columns: Column[] = [
  { key: 'name', label: 'Template' },
  { key: 'category', label: 'Kind' },
  { key: 'body', label: 'Text' },
  { key: 'status', label: 'Status' },
  { key: 'created_at', label: 'Created' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="WhatsApp" description="Send approved templates to people on WhatsApp. Their replies arrive in the Inbox.">
    <template #actions>
      <Badge v-if="account.data.value" variant="secondary">{{ formatNumber(account.data.value.whatsapp_credits) }} WhatsApp credits</Badge>
    </template>
  </PageHeader>

  <TabsRoot v-model="tab">
    <TabsList class="mb-4">
      <TabsTrigger value="send"><Send /> Send</TabsTrigger>
      <TabsTrigger value="templates">Templates <Badge v-if="templates.data.value.length" variant="secondary" class="ml-1">{{ templates.data.value.length }}</Badge></TabsTrigger>
    </TabsList>

    <TabsContent value="send">
      <Alert v-if="!templates.loading.value && !approved.length" variant="warning" class="mb-4">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span>WhatsApp only lets businesses start a conversation with an approved template. You don't have one yet.</span>
          <Button size="sm" variant="outline" @click="tab = 'templates'; createOpen = true">Create a template</Button>
        </div>
      </Alert>
      <div class="grid gap-4 lg:grid-cols-[1fr_22rem]">
        <Card>
          <CardContent class="grid gap-4 pt-6">
            <FormField label="Template" for="wa-template">
              <NativeSelect id="wa-template" v-model="send.templateId" :options="approved.map((t) => ({ value: t.id, label: `${t.name} (${t.language})` }))" placeholder="Choose an approved template" />
            </FormField>
            <FormField label="WhatsApp numbers" for="wa-to" hint="One per line or comma-separated, e.g. 0712345678.">
              <Textarea id="wa-to" v-model="send.to" rows="4" placeholder="0712345678" />
            </FormField>
            <FormField v-if="groups.data.value.length" label="Add a group's numbers" for="wa-group">
              <NativeSelect id="wa-group" :model-value="''" :options="[{ value: '', label: 'Choose a group' }, ...groups.data.value.map((g) => ({ value: g.id, label: g.name }))]" @update:model-value="(v) => v && addGroup(v)" />
            </FormField>
            <template v-if="template && template.param_count">
              <p class="text-sm font-medium">Values</p>
              <div class="grid gap-3 sm:grid-cols-2">
                <FormField v-for="(_, i) in send.params" :key="i" :label="`{{${i + 1}}}`" :for="`wa-p${i}`">
                  <Input :id="`wa-p${i}`" v-model="send.params[i]" maxlength="1024" />
                </FormField>
              </div>
            </template>
            <Alert v-if="sendError" variant="destructive">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span>{{ sendError }}</span>
                <Button v-if="missing && session.can('topups:create')" size="sm" variant="outline" @click="router.push({ name: 'buy', query: { channel: 'whatsapp', credits: String(missing) } })">
                  Buy {{ formatNumber(missing) }} credits
                </Button>
              </div>
            </Alert>
            <div><Button :loading="sendBusy" :disabled="!session.can('whatsapp:send')" @click="sendNow"><Send /> Send on WhatsApp</Button></div>
          </CardContent>
        </Card>
        <Card>
          <CardHeader>
            <CardTitle>Preview</CardTitle>
            <CardDescription>{{ formatNumber(recipients.length) }} {{ recipients.length === 1 ? 'person' : 'people' }}</CardDescription>
          </CardHeader>
          <CardContent>
            <div class="rounded-xl bg-[#e7f8d9] p-3 text-sm whitespace-pre-wrap text-neutral-900 shadow-xs dark:bg-[#1f3a2a] dark:text-neutral-100">{{ preview || 'Choose a template to see the message.' }}</div>
            <p v-if="template" class="text-muted-foreground mt-2 text-xs">{{ categoryName[template.category] ?? template.category }} template: credits per person depend on the kind.</p>
          </CardContent>
        </Card>
      </div>
    </TabsContent>

    <TabsContent value="templates">
      <div class="mb-3 flex justify-end"><Button size="sm" @click="createOpen = true"><Plus /> New template</Button></div>
      <Alert v-if="templates.error.value" variant="destructive">{{ templates.error.value }}</Alert>
      <DataTable v-else :columns="columns" :rows="templates.data.value" :loading="templates.loading.value" empty-title="No templates yet" empty-description="Write one and send it to Meta for review.">
        <template #cell-name="{ row }">
          <span class="font-mono font-medium">{{ (row as WhatsappTemplate).name }}</span>
          <div class="text-muted-foreground text-xs">{{ (row as WhatsappTemplate).language }}</div>
        </template>
        <template #cell-category="{ row }">{{ categoryName[(row as WhatsappTemplate).category] ?? (row as WhatsappTemplate).category }}</template>
        <template #cell-body="{ row }"><span class="line-clamp-2 max-w-md text-sm">{{ (row as WhatsappTemplate).body }}</span></template>
        <template #cell-status="{ row }">
          <Badge :variant="statusVariant((row as WhatsappTemplate).status)" class="capitalize">{{ (row as WhatsappTemplate).status }}</Badge>
          <p v-if="(row as WhatsappTemplate).rejection_reason" class="text-destructive mt-1 max-w-xs text-xs">{{ (row as WhatsappTemplate).rejection_reason }}</p>
        </template>
        <template #cell-created_at="{ row }">{{ formatDate((row as WhatsappTemplate).created_at) }}</template>
        <template #cell-actions="{ row }">
          <Button v-if="(row as WhatsappTemplate).status === 'pending'" size="sm" variant="ghost" @click="refresh(row as WhatsappTemplate)"><RefreshCw /> Check status</Button>
        </template>
      </DataTable>
    </TabsContent>
  </TabsRoot>

  <Dialog v-model:open="createOpen" title="New WhatsApp template" description="Meta reviews every template. Use {{1}}, {{2}}… where your values go.">
    <form id="wa-template-form" class="grid gap-4" @submit.prevent="createTemplate">
      <div class="grid grid-cols-[1fr_7rem] gap-3">
        <FormField label="Name" for="wt-name" required hint="Lower-case letters, digits and _"><Input id="wt-name" v-model="form.name" required class="font-mono" placeholder="order_ready" /></FormField>
        <FormField label="Language" for="wt-lang" required><Input id="wt-lang" v-model="form.language" required placeholder="en" /></FormField>
      </div>
      <FormField label="Kind" for="wt-cat" hint="Updates are about something the person did (an order, a booking); marketing is offers; login codes are one-time passwords.">
        <NativeSelect id="wt-cat" v-model="form.category" :options="[{ value: 'utility', label: 'Updates (utility)' }, { value: 'marketing', label: 'Marketing' }, { value: 'authentication', label: 'Login codes' }]" />
      </FormField>
      <FormField label="Text" for="wt-body" required>
        <Textarea id="wt-body" v-model="form.body" rows="4" required maxlength="1024" placeholder="Hi {{1}}, your order {{2}} is ready for pickup." />
      </FormField>
      <div v-if="form.examples.length" class="grid gap-3 sm:grid-cols-2">
        <FormField v-for="(_, i) in form.examples" :key="i" :label="`Example for {{${i + 1}}}`" :for="`wt-ex${i}`" required>
          <Input :id="`wt-ex${i}`" v-model="form.examples[i]" required :placeholder="i === 0 ? 'Jane' : ''" />
        </FormField>
      </div>
    </form>
    <template #footer>
      <Button variant="outline" @click="createOpen = false">Cancel</Button>
      <Button type="submit" form="wa-template-form">Send for review</Button>
    </template>
  </Dialog>
</template>
