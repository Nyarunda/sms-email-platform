<script setup lang="ts">
import {
  Alert,
  ApiError,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Checkbox,
  FormField,
  formatNumber,
  Input,
  Label,
  NativeSelect,
  PageHeader,
  smsSegments,
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
  Textarea,
  toast,
} from '@stemic/ui'
import { CalendarClock, Mail, MessageSquare } from 'lucide-vue-next'
import { computed, reactive, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Group, SendResult, Template } from '../types'

interface SenderId {
  name: string
  status: string
  is_default: boolean
}

const session = useSession()
const router = useRouter()
const route = useRoute()
const channel = ref<'sms' | 'email'>(session.can('sms:send') ? 'sms' : 'email')

const groups = useResource(
  () => (session.can('contacts:manage') ? api.get<Group[]>('/v1/groups') : Promise.resolve([])),
  [] as Group[],
)
const templates = useResource(
  () => (session.can('templates:manage') ? api.get<Template[]>('/v1/templates') : Promise.resolve([])),
  [] as Template[],
)
const senders = useResource(
  () => api.get<SenderId[]>('/v1/sender-ids').catch(() => [] as SenderId[]),
  [] as SenderId[],
)

const form = reactive({
  to: '',
  groupIds: [] as string[],
  templateId: '',
  message: '',
  subject: '',
  html: '',
  from: '',
  later: false,
  sendAt: '',
  repeat: 'none',
  name: '',
})
// "Send" on the Groups page opens this with ?group=<id> already ticked.
if (typeof route.query.group === 'string') form.groupIds = [route.query.group]
const busy = ref(false)
const error = ref<string | null>(null)

/** A send refused for lack of credits: offer to buy exactly what's missing. */
interface Shortfall {
  channel: string
  needed: number
  available: number
}
const shortfall = ref<Shortfall | null>(null)
const channelName = (c: string) => (c === 'sms' ? 'SMS' : c === 'email' ? 'email' : c === 'whatsapp' ? 'WhatsApp' : c)
function buyMissing() {
  const s = shortfall.value
  if (!s) return
  void router.push({ name: 'buy', query: { channel: s.channel, credits: String(Math.max(s.needed - s.available, 1)) } })
}

const recipients = computed(() =>
  form.to
    .split(/[\n,;]/)
    .map((r) => r.trim())
    .filter(Boolean),
)
const groupMembers = computed(() =>
  groups.data.value.filter((g) => form.groupIds.includes(g.id)).reduce((n, g) => n + g.members, 0),
)
const audience = computed(() => recipients.value.length + groupMembers.value)
const segments = computed(() => smsSegments(form.message))
const estimate = computed(() => audience.value * (channel.value === 'sms' ? Math.max(1, segments.value.segments) : 1))
const channelTemplates = computed(() => templates.data.value.filter((t) => t.channel === channel.value))
const activeSenders = computed(() => senders.data.value.filter((s) => s.status === 'active'))

watch(
  () => form.templateId,
  (id) => {
    const template = templates.data.value.find((t) => t.id === id)
    if (template) {
      form.message = template.body
      form.subject = template.subject ?? ''
      form.html = template.body_html ?? ''
    }
  },
)
watch(channel, () => {
  form.templateId = ''
  error.value = null
  shortfall.value = null
})

async function submit() {
  error.value = null
  if (!audience.value) {
    error.value = 'Add at least one recipient or group.'
    return
  }
  if (!form.message.trim()) {
    error.value = 'Write a message or choose a template.'
    return
  }
  const body: Record<string, unknown> = {
    channel: channel.value,
    to: recipients.value,
    group_ids: form.groupIds,
  }
  // A chosen template is copied into the boxes above, so what's on screen
  // (edited or not) is exactly what's sent.
  body.message = form.message
  if (channel.value === 'email') {
    if (form.subject.trim()) body.subject = form.subject
    if (form.html.trim()) body.html = form.html
  }
  if (form.from) body.from = form.from
  if (form.later && form.sendAt) {
    body.send_at = new Date(form.sendAt).toISOString()
    body.repeat = form.repeat
    if (form.name.trim()) body.name = form.name.trim()
  }
  busy.value = true
  shortfall.value = null
  let result: SendResult | undefined
  try {
    result = await api.post<SendResult>('/v1/send', body, { 'Idempotency-Key': crypto.randomUUID() })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
    const b = err instanceof ApiError ? (err.body as Partial<Shortfall> | null) : null
    if (err instanceof ApiError && err.status === 402 && b?.channel && typeof b.needed === 'number') {
      shortfall.value = { channel: b.channel, needed: b.needed, available: b.available ?? 0 }
      error.value = `Not enough ${channelName(b.channel)} credits: this needs ${formatNumber(b.needed)} and you have ${formatNumber(b.available ?? 0)}.`
    }
    return
  } finally {
    busy.value = false
  }
  if (!result) return
  if (result.batch_id) {
    const n = result.messages ?? audience.value
    toast.success(`Sending to ${formatNumber(n)} ${n === 1 ? 'person' : 'people'}`)
    await router.push({ name: 'batch', params: { id: result.batch_id } })
  } else {
    toast.success('Scheduled')
    await router.push({ name: 'schedules' })
  }
}
</script>

<template>
  <PageHeader title="Send a message" description="To phone numbers, email addresses or whole groups." />

  <form class="grid gap-4 lg:grid-cols-3" @submit.prevent="submit">
    <div class="grid gap-4 lg:col-span-2">
      <Card>
        <CardContent class="grid gap-5">
          <TabsRoot v-model="channel">
            <TabsList>
              <TabsTrigger v-if="session.can('sms:send')" value="sms"><MessageSquare /> SMS</TabsTrigger>
              <TabsTrigger v-if="session.can('email:send')" value="email"><Mail /> Email</TabsTrigger>
            </TabsList>
            <TabsContent value="sms" />
            <TabsContent value="email" />
          </TabsRoot>

          <Alert v-if="error" variant="destructive">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span>{{ error }}</span>
              <Button v-if="shortfall && session.can('topups:create')" type="button" size="sm" variant="outline" @click="buyMissing">
                Buy {{ formatNumber(Math.max(shortfall.needed - shortfall.available, 1)) }} credits
              </Button>
            </div>
          </Alert>

          <FormField
            label="Recipients"
            for="to"
            :hint="channel === 'sms' ? 'Phone numbers like 0712345678 or +254712345678. One per line or comma-separated.' : 'Email addresses, one per line or comma-separated.'"
          >
            <Textarea id="to" v-model="form.to" rows="3" :placeholder="channel === 'sms' ? '+254712345678' : 'jane@example.com'" />
          </FormField>

          <div v-if="groups.data.value.length" class="grid gap-2">
            <Label>Groups</Label>
            <div class="grid gap-2 sm:grid-cols-2">
              <label
                v-for="group in groups.data.value"
                :key="group.id"
                class="hover:bg-accent/50 flex cursor-pointer items-center gap-3 rounded-md border px-3 py-2 text-sm"
              >
                <Checkbox
                  :model-value="form.groupIds.includes(group.id)"
                  @update:model-value="(on: boolean | undefined) => (form.groupIds = on ? [...form.groupIds, group.id] : form.groupIds.filter((g) => g !== group.id))"
                />
                <span class="flex-1">{{ group.name }}</span>
                <span class="text-muted-foreground tabular-nums">{{ formatNumber(group.members) }}</span>
              </label>
            </div>
          </div>

          <FormField v-if="channelTemplates.length" label="Template" for="template">
            <NativeSelect
              id="template"
              v-model="form.templateId"
              placeholder="No template"
              :options="channelTemplates.map((t) => ({ value: t.id, label: t.name }))"
            />
          </FormField>

          <FormField v-if="channel === 'email'" label="Subject" for="subject">
            <Input id="subject" v-model="form.subject" />
          </FormField>

          <FormField label="Message" for="message" hint="Personalise with {{name}} or any contact field. Add a fallback for people without one: {{name|Customer}}.">
            <Textarea id="message" v-model="form.message" rows="6" />
          </FormField>
          <p v-if="channel === 'sms' && form.message" class="text-muted-foreground -mt-3 text-xs" aria-live="polite">
            {{ segments.length }} characters · {{ segments.segments }} SMS part{{ segments.segments === 1 ? '' : 's' }}
            <span v-if="segments.unicode">· contains emoji or non-Latin characters (70 per part)</span>
          </p>

          <FormField v-if="channel === 'email'" label="HTML version (optional)" for="html">
            <Textarea id="html" v-model="form.html" rows="5" placeholder="<p>Hello {{name}}</p>" />
          </FormField>

          <FormField v-if="channel === 'sms' && activeSenders.length" label="Sender ID" for="from">
            <NativeSelect
              id="from"
              v-model="form.from"
              placeholder="Default"
              :options="activeSenders.map((s) => ({ value: s.name, label: s.is_default ? `${s.name} (default)` : s.name }))"
            />
          </FormField>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle class="flex items-center gap-2"><CalendarClock class="size-4" /> Schedule</CardTitle>
          <CardDescription>Send now, later, or on repeat.</CardDescription>
        </CardHeader>
        <CardContent class="grid gap-4">
          <label class="flex items-center gap-2 text-sm"><Checkbox v-model="form.later" /> Send later</label>
          <div v-if="form.later" class="grid gap-4 sm:grid-cols-3">
            <FormField label="When" for="send-at">
              <Input id="send-at" v-model="form.sendAt" type="datetime-local" required />
            </FormField>
            <FormField label="Repeat" for="repeat">
              <NativeSelect
                id="repeat"
                v-model="form.repeat"
                :options="[
                  { value: 'none', label: 'Once' },
                  { value: 'daily', label: 'Every day' },
                  { value: 'weekly', label: 'Every week' },
                ]"
              />
            </FormField>
            <FormField label="Name" for="name">
              <Input id="name" v-model="form.name" placeholder="Monthly reminder" />
            </FormField>
          </div>
        </CardContent>
      </Card>
    </div>

    <div>
      <Card class="lg:sticky lg:top-20">
        <CardHeader>
          <CardTitle>Summary</CardTitle>
        </CardHeader>
        <CardContent class="grid gap-3 text-sm">
          <div class="flex justify-between"><span class="text-muted-foreground">Recipients</span><span class="tabular-nums">{{ formatNumber(recipients.length) }}</span></div>
          <div class="flex justify-between"><span class="text-muted-foreground">From groups</span><span class="tabular-nums">{{ formatNumber(groupMembers) }}</span></div>
          <div v-if="channel === 'sms'" class="flex justify-between"><span class="text-muted-foreground">Parts per SMS</span><span class="tabular-nums">{{ Math.max(1, segments.segments) }}</span></div>
          <div class="flex justify-between border-t pt-3 font-medium">
            <span>Estimated credits</span><span class="tabular-nums">{{ formatNumber(estimate) }}</span>
          </div>
          <p class="text-muted-foreground text-xs">
            Opted-out, duplicate and bounced recipients are skipped and not charged. Personalised messages may differ in length.
          </p>
          <Button type="submit" class="mt-2 w-full" :loading="busy">{{ form.later ? 'Schedule' : 'Send now' }}</Button>
        </CardContent>
      </Card>
    </div>
  </form>
</template>
