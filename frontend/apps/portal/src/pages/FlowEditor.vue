<script setup lang="ts">
import {
  Alert,
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  confirm,
  DataTable,
  Dialog,
  formatDate,
  formatNumber,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  Skeleton,
  TabsContent,
  TabsList,
  TabsRoot,
  TabsTrigger,
  Textarea,
  toast,
  type Column,
} from '@stemic/ui'
import { ArrowLeft, Phone, Plus, RotateCcw, Save, Send, Trash2 } from 'lucide-vue-next'
import { computed, nextTick, reactive, ref, watch } from 'vue'
import { onBeforeRouteLeave, useRoute, useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type {
  Branch,
  ContactPage,
  Flow,
  FlowDefinition,
  FlowNode,
  FlowResults,
  FlowSession,
  Group,
  InboundNumberOption,
  InputKind,
  Keyword,
  SimulatorScreen,
} from '../types'

/**
 * Builds a USSD menu or SMS survey screen by screen, tries it on a pretend
 * phone, then shows who answered what.
 */
const route = useRoute()
const router = useRouter()
const session = useSession()
const id = computed(() => String(route.params.id))
const flow = useResource(() => api.get<Flow>(`/v1/flows/${id.value}`), null as Flow | null)
const canEdit = computed(() => session.can('flows:manage'))

// ---------------------------------------------------------------------------
// The draft being edited
// ---------------------------------------------------------------------------
const name = ref('')
const draft = ref<FlowDefinition>({ start: '', nodes: {} })
/** Screen ids in the order shown: the first screen, then as added. */
const order = ref<string[]>([])
const saved = ref('')
const dirty = computed(() => JSON.stringify({ n: name.value, d: draft.value }) !== saved.value)

watch(
  () => flow.data.value,
  (f) => {
    if (!f) return
    name.value = f.name
    draft.value = JSON.parse(JSON.stringify(f.definition)) as FlowDefinition
    const ids = Object.keys(draft.value.nodes)
    order.value = [draft.value.start, ...ids.filter((i) => i !== draft.value.start)]
    saved.value = JSON.stringify({ n: name.value, d: draft.value })
  },
)
onBeforeRouteLeave(async () => {
  if (!dirty.value) return true
  return confirm({ title: 'Leave without saving?', description: 'Your changes to this menu will be lost.', confirmLabel: 'Leave', destructive: true })
})

const isUssd = computed(() => flow.data.value?.kind === 'ussd')
/** USSD screens hold 182 characters; survey questions three SMS parts. */
const limit = computed(() => (isUssd.value ? 182 : 459))
const screenOptions = computed(() => order.value.map((i) => ({ value: i, label: `${i}: ${summary(draft.value.nodes[i])}` })))
/** Answers saved by earlier screens, for {{name}} and branch tests. */
const VAR_EXAMPLE = '{' + '{name}' + '}'
const varList = computed(() => savedNames.value.map((n) => '{' + `{${n}}` + '}').join(', '))
const savedNames = computed(() =>
  [...new Set(Object.values(draft.value.nodes).flatMap((n) => (n.type === 'end' ? [] : n.save_as ? [n.save_as] : [])))],
)

function summary(n: FlowNode | undefined) {
  if (!n) return 'missing'
  const text = n.text.replace(/\s+/g, ' ')
  return text.length > 32 ? `${text.slice(0, 32)}…` : text
}
/** How long the screen is as the phone shows it (menus list their options). */
function screenLength(n: FlowNode) {
  if (n.type !== 'menu') return [...n.text].length
  return [...n.text].length + n.options.reduce((sum, o, i) => sum + `\n${i + 1}. ${o.label}`.length, 0)
}
const typeName: Record<string, string> = { menu: 'Menu (numbered choices)', input: 'Question (they type an answer)', end: 'Last screen' }

function newId(base: string) {
  let i = 1
  while (draft.value.nodes[`${base}${i}`]) i++
  return `${base}${i}`
}
function addScreen(type: FlowNode['type']): string {
  const nodeId = newId(type === 'menu' ? 'menu' : type === 'input' ? 'question' : 'end')
  const fallback = order.value.find((i) => draft.value.nodes[i]?.type === 'end') ?? nodeId
  const node: FlowNode =
    type === 'menu'
      ? { type: 'menu', text: 'Choose an option', options: [{ label: 'Option one', next: fallback }] }
      : type === 'input'
        ? { type: 'input', text: 'Your question', save_as: newId('answer'), kind: 'text', next: fallback }
        : { type: 'end', text: 'Thank you!' }
  draft.value.nodes[nodeId] = node
  order.value.push(nodeId)
  void nextTick(() => document.getElementById(`screen-${nodeId}`)?.scrollIntoView({ behavior: 'smooth', block: 'center' }))
  return nodeId
}
function changeType(nodeId: string, type: string) {
  const old = draft.value.nodes[nodeId]
  if (!old || old.type === type) return
  const text = old.text
  const next = order.value.find((i) => i !== nodeId && draft.value.nodes[i]?.type === 'end') ?? nodeId
  draft.value.nodes[nodeId] =
    type === 'menu'
      ? { type: 'menu', text, options: [{ label: 'Option one', next }] }
      : type === 'input'
        ? { type: 'input', text, save_as: newId('answer'), kind: 'text', next }
        : { type: 'end', text }
}
/** Which screens lead to this one. */
function usedBy(nodeId: string) {
  return order.value.filter((i) => {
    const n = draft.value.nodes[i]
    if (!n || i === nodeId) return false
    if (n.type === 'menu') return n.options.some((o) => o.next === nodeId)
    if (n.type === 'input') return n.next === nodeId || (n.branches ?? []).some((b) => b.next === nodeId)
    return false
  })
}
async function removeScreen(nodeId: string) {
  const refs = usedBy(nodeId)
  if (nodeId === draft.value.start) return toast.error('This is the first screen. Make another screen first, then delete this one.')
  if (refs.length) return toast.error(`Screens ${refs.join(', ')} still lead here. Point them elsewhere first.`)
  if (!(await confirm({ title: `Delete screen ${nodeId}?`, confirmLabel: 'Delete', destructive: true }))) return
  delete draft.value.nodes[nodeId]
  order.value = order.value.filter((i) => i !== nodeId)
}
function setStart(nodeId: string) {
  draft.value.start = nodeId
  order.value = [nodeId, ...order.value.filter((i) => i !== nodeId)]
}
/** "+ New screen" in a "goes to" list makes one and points there. */
function pickNext(current: string, value: string | undefined, assign: (v: string) => void) {
  if (value === '__new_end') assign(addScreen('end'))
  else if (value === '__new_input') assign(addScreen('input'))
  else if (value === '__new_menu') assign(addScreen('menu'))
  else if (value) assign(value)
  else assign(current)
}
const nextOptions = computed(() => [
  ...screenOptions.value,
  { value: '__new_input', label: '+ New question' },
  { value: '__new_menu', label: '+ New menu' },
  { value: '__new_end', label: '+ New last screen' },
])

// ---- Branches ("conditional questions") ----
const OPS = [
  { value: 'eq', label: 'is' },
  { value: 'in', label: 'is one of (comma-separated)' },
  { value: 'contains', label: 'contains' },
  { value: 'lt', label: 'is less than' },
  { value: 'gt', label: 'is more than' },
  { value: 'between', label: 'is between' },
]
function addBranch(n: Extract<FlowNode, { type: 'input' }>) {
  ;(n.branches ??= []).push({ when: { op: 'eq', value: '' }, next: n.next })
}
function setOp(b: Branch, op: string) {
  b.when =
    op === 'in'
      ? { op: 'in', values: [] }
      : op === 'lt' || op === 'gt'
        ? { op, value: 0 }
        : op === 'between'
          ? { op: 'between', min: 1, max: 3 }
          : { op: op as 'eq' | 'contains', value: '' }
}

// ---- Save and go live ----
const saving = ref(false)
const saveError = ref<string | null>(null)
function cleaned(): FlowDefinition {
  const nodes: Record<string, FlowNode> = {}
  for (const nodeId of order.value) {
    const n = JSON.parse(JSON.stringify(draft.value.nodes[nodeId])) as FlowNode
    if (n.type === 'menu') {
      n.options = n.options.map((o) => (o.value?.trim() ? o : { label: o.label, next: o.next }))
      if (!n.save_as?.trim()) delete n.save_as
    }
    if (n.type === 'input') {
      n.branches = (n.branches ?? []).map((b) => {
        const when = b.when.op === 'in' ? { op: 'in' as const, values: b.when.values.map((v) => v.trim()).filter(Boolean) } : b.when
        return b.var ? { when, var: b.var, next: b.next } : { when, next: b.next }
      })
      if (!n.branches.length) delete n.branches
    }
    nodes[nodeId] = n
  }
  return { start: draft.value.start, nodes }
}
async function save(): Promise<boolean> {
  saving.value = true
  saveError.value = null
  try {
    const updated = await api.patch<Flow>(`/v1/flows/${id.value}`, { name: name.value.trim(), definition: cleaned() })
    flow.data.value = updated
    toast.success('Saved')
    return true
  } catch (err) {
    saveError.value = err instanceof Error ? err.message : String(err)
    return false
  } finally {
    saving.value = false
  }
}
async function setStatus(status: 'live' | 'closed') {
  if (dirty.value && !(await save())) return
  if (
    status === 'closed' &&
    !(await confirm({ title: 'Close it?', description: isUssd.value ? 'People dialling the code are told the service is closed.' : 'Replies to the survey are no longer recorded.', confirmLabel: 'Close' }))
  )
    return
  const updated = await run(() => api.patch<Flow>(`/v1/flows/${id.value}`, { status }), status === 'live' ? 'It is live' : 'Closed')
  if (updated) flow.data.value = updated
}
async function remove() {
  if (!(await confirm({ title: `Delete ${flow.data.value?.name}?`, description: 'Its answers are deleted too.', confirmLabel: 'Delete', destructive: true }))) return
  if (await run(() => api.del(`/v1/flows/${id.value}`), 'Deleted')) {
    saved.value = JSON.stringify({ n: name.value, d: draft.value })
    await router.push({ name: 'flows' })
  }
}

// ---------------------------------------------------------------------------
// Phone simulator
// ---------------------------------------------------------------------------
const sim = ref<SimulatorScreen | null>(null)
const simInput = ref('')
const simBusy = ref(false)
const simError = ref<string | null>(null)
async function simStart() {
  simError.value = null
  if (dirty.value && !(await save())) return
  simBusy.value = true
  try {
    sim.value = await api.post<SimulatorScreen>(`/v1/flows/${id.value}/simulate`, {})
    simInput.value = ''
  } catch (err) {
    simError.value = err instanceof Error ? err.message : String(err)
  } finally {
    simBusy.value = false
  }
}
async function simAnswer() {
  if (!sim.value || sim.value.end) return
  simBusy.value = true
  simError.value = null
  try {
    sim.value = await api.post<SimulatorScreen>(`/v1/flows/${id.value}/simulate`, { session: sim.value.session, input: simInput.value })
    simInput.value = ''
  } catch (err) {
    simError.value = err instanceof Error ? err.message : String(err)
  } finally {
    simBusy.value = false
  }
}

// ---------------------------------------------------------------------------
// Results and people
// ---------------------------------------------------------------------------
const tab = ref('build')
const results = ref<FlowResults | null>(null)
const people = ref<FlowSession[]>([])
const peopleStatus = ref('')
async function loadResults() {
  results.value = (await run(() => api.get<FlowResults>(`/v1/flows/${id.value}/results`))) ?? null
}
async function loadPeople() {
  people.value = (await run(() => api.get<FlowSession[]>(`/v1/flows/${id.value}/sessions`, { status: peopleStatus.value || undefined, limit: 200 }))) ?? []
}
watch(tab, (t) => {
  if (t === 'results') void loadResults()
  if (t === 'people') void loadPeople()
})
watch(peopleStatus, () => void loadPeople())
const peopleColumns: Column[] = [
  { key: 'started_at', label: 'Started' },
  { key: 'phone', label: 'Phone' },
  { key: 'channel', label: 'By' },
  { key: 'status', label: 'Status' },
  { key: 'answers', label: 'Answers' },
]
function downloadCsv() {
  const keys = savedNames.value
  const quote = (v: string) => (/[",\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v)
  const lines = [['started', 'phone', 'status', ...keys].join(',')]
  for (const p of people.value) lines.push([p.started_at, p.phone, p.status, ...keys.map((k) => p.answers[k] ?? '')].map((v) => quote(String(v))).join(','))
  const url = URL.createObjectURL(new Blob([lines.join('\n')], { type: 'text/csv' }))
  const a = document.createElement('a')
  a.href = url
  a.download = `${name.value || 'answers'}.csv`
  a.click()
  URL.revokeObjectURL(url)
}

// ---------------------------------------------------------------------------
// Send a survey by SMS
// ---------------------------------------------------------------------------
const sendOpen = ref(false)
const numbers = useResource(() => api.get<InboundNumberOption[]>('/v1/inbound-numbers'), [] as InboundNumberOption[])
const keywords = useResource(() => api.get<Keyword[]>('/v1/keywords'), [] as Keyword[])
const groups = useResource(() => api.get<Group[]>('/v1/groups'), [] as Group[])
/** Numbers replies can come back to: yours, or shared ones where you have a keyword. */
const replyOptions = computed(() =>
  numbers.data.value
    .filter((n) => n.dedicated || keywords.data.value.some((k) => k.number === n.number && k.is_active))
    .map((n) => {
      const kw = keywords.data.value.find((k) => k.number === n.number && k.is_active)
      return { value: n.number, label: n.dedicated ? `${n.number} (yours)` : `${n.number} with keyword ${kw?.keyword}` }
    }),
)
const survey = reactive({ to: '', replyTo: '' })
const surveyRecipients = computed(() => survey.to.split(/[\n,;]+/).map((r) => r.trim()).filter(Boolean))
const sending = ref(false)
async function addGroup(groupId: string | undefined) {
  if (!groupId) return
  const page = await run(() => api.get<ContactPage>('/v1/contacts', { group_id: groupId, limit: 200 }))
  if (!page) return
  const phones = page.contacts.map((c) => c.phone).filter((p): p is string => !!p)
  survey.to = [...new Set([...surveyRecipients.value, ...phones])].join('\n')
}
async function sendSurvey() {
  sending.value = true
  const result = await run(
    () => api.post<{ batch_id?: string }>(`/v1/flows/${id.value}/send`, { to: surveyRecipients.value, reply_to: survey.replyTo }),
    `Survey sent to ${formatNumber(surveyRecipients.value.length)} ${surveyRecipients.value.length === 1 ? 'person' : 'people'}`,
  )
  sending.value = false
  if (result) {
    sendOpen.value = false
    survey.to = ''
    if (result.batch_id) await router.push({ name: 'batch', params: { id: result.batch_id } })
  }
}
watch(replyOptions, (opts) => {
  if (!survey.replyTo && opts[0]) survey.replyTo = opts[0].value
})

const statusVariant = (s: string) => (s === 'live' || s === 'completed' ? 'success' : s === 'closed' || s === 'abandoned' ? 'secondary' : 'warning')
const KINDS: { value: InputKind; label: string }[] = [
  { value: 'text', label: 'Any text' },
  { value: 'number', label: 'A number' },
  { value: 'phone', label: 'A phone number' },
  { value: 'rating', label: 'A rating, 1 to 5' },
]
const maxCount = (top: { count: number }[]) => Math.max(1, ...top.map((t) => t.count))
</script>

<template>
  <Alert v-if="flow.error.value" variant="destructive">{{ flow.error.value }}</Alert>
  <div v-else-if="!flow.data.value" class="grid gap-4"><Skeleton class="h-10 w-72" /><Skeleton class="h-96 rounded-xl" /></div>
  <template v-else>
    <PageHeader :title="flow.data.value.name" :description="`${isUssd ? 'USSD menu' : 'SMS survey'} · changed ${formatDate(flow.data.value.updated_at)}`">
      <template #actions>
        <Button size="sm" variant="ghost" @click="router.push({ name: 'flows' })"><ArrowLeft /> All</Button>
        <Badge :variant="statusVariant(flow.data.value.status)" class="capitalize">{{ flow.data.value.status }}</Badge>
        <template v-if="canEdit">
          <Button v-if="dirty" size="sm" :loading="saving" @click="save"><Save /> Save</Button>
          <Button v-if="flow.data.value.status !== 'live'" size="sm" variant="outline" @click="setStatus('live')">Go live</Button>
          <Button v-else size="sm" variant="outline" @click="setStatus('closed')">Close</Button>
          <Button v-if="!isUssd && flow.data.value.status === 'live'" size="sm" @click="sendOpen = true"><Send /> Send survey</Button>
        </template>
      </template>
    </PageHeader>

    <Alert v-if="isUssd && flow.data.value.status === 'live'" class="mb-4">Live. Pick the code it answers on in USSD and surveys.</Alert>
    <Alert v-if="saveError" variant="destructive" class="mb-4">{{ saveError }}</Alert>

    <TabsRoot v-model="tab">
      <TabsList class="mb-4">
        <TabsTrigger value="build">Screens</TabsTrigger>
        <TabsTrigger value="results">Results</TabsTrigger>
        <TabsTrigger value="people">People</TabsTrigger>
      </TabsList>

      <TabsContent value="build">
        <div class="grid items-start gap-4 xl:grid-cols-[1fr_20rem]">
          <div class="grid gap-4">
            <Card>
              <CardContent class="grid gap-4 pt-6 sm:grid-cols-2">
                <FormField label="Name" for="fl-name"><Input id="fl-name" v-model="name" maxlength="100" :disabled="!canEdit" /></FormField>
                <FormField label="First screen" for="fl-start">
                  <NativeSelect id="fl-start" :model-value="draft.start" :options="screenOptions" :disabled="!canEdit" @update:model-value="(v) => v && setStart(v)" />
                </FormField>
                <p class="text-muted-foreground text-xs sm:col-span-2">
                  Use <code>{{ VAR_EXAMPLE }}</code> in any text to repeat an earlier answer<template v-if="savedNames.length">: {{ varList }}</template>.
                </p>
              </CardContent>
            </Card>

            <Card v-for="nodeId in order" :id="`screen-${nodeId}`" :key="nodeId">
              <template v-if="draft.nodes[nodeId]">
                <CardHeader class="flex flex-row flex-wrap items-center justify-between gap-2">
                  <CardTitle class="flex items-center gap-2 font-mono text-sm">
                    {{ nodeId }}
                    <Badge v-if="nodeId === draft.start" variant="success" class="font-sans">First</Badge>
                  </CardTitle>
                  <div class="flex items-center gap-1">
                    <NativeSelect size="sm" class="w-60" :model-value="draft.nodes[nodeId]!.type" :options="Object.entries(typeName).map(([value, label]) => ({ value, label }))" :disabled="!canEdit" @update:model-value="(v) => v && changeType(nodeId, v)" />
                    <Button v-if="canEdit" size="icon-sm" variant="ghost" :aria-label="`Delete ${nodeId}`" @click="removeScreen(nodeId)"><Trash2 /></Button>
                  </div>
                </CardHeader>
                <CardContent class="grid gap-4">
                  <FormField :label="draft.nodes[nodeId]!.type === 'menu' ? 'Heading' : draft.nodes[nodeId]!.type === 'input' ? 'Question' : 'Text'" :for="`t-${nodeId}`" :error="screenLength(draft.nodes[nodeId]!) > limit ? `Too long for one ${isUssd ? 'USSD screen' : 'survey question'}: ${screenLength(draft.nodes[nodeId]!)} of ${limit} characters.` : null" :hint="`${screenLength(draft.nodes[nodeId]!)} of ${limit} characters${draft.nodes[nodeId]!.type === 'menu' ? ', with the choices' : ''}`">
                    <Textarea :id="`t-${nodeId}`" v-model="draft.nodes[nodeId]!.text" rows="2" :disabled="!canEdit" />
                  </FormField>

                  <!-- Menu -->
                  <template v-if="draft.nodes[nodeId]!.type === 'menu'">
                    <div class="grid gap-2">
                      <p class="text-sm font-medium">Choices</p>
                      <div v-for="(o, i) in (draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).options" :key="i" class="grid items-center gap-2 sm:grid-cols-[2rem_1fr_1fr_auto]">
                        <span class="text-muted-foreground text-sm tabular-nums">{{ i + 1 }}.</span>
                        <Input v-model="o.label" placeholder="What they see" :aria-label="`Choice ${i + 1}`" :disabled="!canEdit" />
                        <NativeSelect size="sm" :model-value="o.next" :options="nextOptions" :aria-label="`Choice ${i + 1} goes to`" :disabled="!canEdit" @update:model-value="(v) => pickNext(o.next, v, (x) => (o.next = x))" />
                        <Button v-if="canEdit" size="icon-sm" variant="ghost" :aria-label="`Remove choice ${i + 1}`" :disabled="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).options.length < 2" @click="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).options.splice(i, 1)"><Trash2 /></Button>
                      </div>
                      <div v-if="canEdit"><Button size="sm" variant="ghost" @click="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).options.push({ label: '', next: (draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).options[0]?.next ?? nodeId })"><Plus /> Add choice</Button></div>
                    </div>
                    <FormField label="Remember their choice as" :for="`s-${nodeId}`" hint="Optional, for results and {{…}} later, e.g. choice.">
                      <Input :id="`s-${nodeId}`" v-model="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'menu' }>).save_as" class="font-mono" :disabled="!canEdit" />
                    </FormField>
                  </template>

                  <!-- Question -->
                  <template v-else-if="draft.nodes[nodeId]!.type === 'input'">
                    <div class="grid gap-3 sm:grid-cols-3">
                      <FormField label="Save the answer as" :for="`s-${nodeId}`"><Input :id="`s-${nodeId}`" v-model="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).save_as" class="font-mono" :disabled="!canEdit" /></FormField>
                      <FormField label="They answer with" :for="`k-${nodeId}`">
                        <NativeSelect :id="`k-${nodeId}`" :model-value="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).kind ?? 'text'" :options="KINDS" :disabled="!canEdit" @update:model-value="(v) => ((draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).kind = (v ?? 'text') as InputKind)" />
                      </FormField>
                      <FormField label="Then go to" :for="`n-${nodeId}`">
                        <NativeSelect :id="`n-${nodeId}`" :model-value="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).next" :options="nextOptions" :disabled="!canEdit" @update:model-value="(v) => pickNext((draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).next, v, (x) => ((draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).next = x))" />
                      </FormField>
                    </div>
                    <div class="grid gap-2">
                      <p class="text-sm font-medium">Unless… <span class="text-muted-foreground font-normal">(checked in order; the first that matches decides)</span></p>
                      <div v-for="(b, bi) in (draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).branches ?? []" :key="bi" class="bg-muted/30 grid items-center gap-2 rounded-lg border p-2 lg:grid-cols-[9rem_10rem_1fr_10rem_auto]">
                        <NativeSelect size="sm" :model-value="b.var ?? ''" :options="[{ value: '', label: 'the answer' }, ...savedNames.map((n) => ({ value: n, label: `earlier: ${n}` }))]" :disabled="!canEdit" @update:model-value="(v) => (v ? (b.var = v) : delete b.var)" />
                        <NativeSelect size="sm" :model-value="b.when.op" :options="OPS" :disabled="!canEdit" @update:model-value="(v) => v && setOp(b, v)" />
                        <div class="flex gap-2">
                          <Input v-if="b.when.op === 'eq' || b.when.op === 'contains'" v-model="b.when.value" placeholder="yes" :disabled="!canEdit" />
                          <Input v-else-if="b.when.op === 'in'" :model-value="b.when.values.join(', ')" placeholder="yes, y, ok" :disabled="!canEdit" @update:model-value="(v) => b.when.op === 'in' && (b.when.values = String(v ?? '').split(','))" />
                          <Input v-else-if="b.when.op === 'lt' || b.when.op === 'gt'" :model-value="b.when.value" type="number" :disabled="!canEdit" @update:model-value="(v) => (b.when.op === 'lt' || b.when.op === 'gt') && (b.when.value = Number(v))" />
                          <template v-else-if="b.when.op === 'between'">
                            <Input :model-value="b.when.min" type="number" aria-label="From" :disabled="!canEdit" @update:model-value="(v) => b.when.op === 'between' && (b.when.min = Number(v))" />
                            <Input :model-value="b.when.max" type="number" aria-label="To" :disabled="!canEdit" @update:model-value="(v) => b.when.op === 'between' && (b.when.max = Number(v))" />
                          </template>
                        </div>
                        <NativeSelect size="sm" :model-value="b.next" :options="nextOptions" aria-label="Go to" :disabled="!canEdit" @update:model-value="(v) => pickNext(b.next, v, (x) => (b.next = x))" />
                        <Button v-if="canEdit" size="icon-sm" variant="ghost" aria-label="Remove condition" @click="(draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>).branches!.splice(bi, 1)"><Trash2 /></Button>
                      </div>
                      <div v-if="canEdit"><Button size="sm" variant="ghost" @click="addBranch(draft.nodes[nodeId] as Extract<FlowNode, { type: 'input' }>)"><Plus /> Add a condition</Button></div>
                    </div>
                  </template>
                  <p v-if="usedBy(nodeId).length" class="text-muted-foreground text-xs">Reached from {{ usedBy(nodeId).join(', ') }}.</p>
                  <p v-else-if="nodeId !== draft.start" class="text-warning text-xs">Nothing leads here yet.</p>
                </CardContent>
              </template>
            </Card>

            <div v-if="canEdit" class="flex flex-wrap gap-2">
              <Button size="sm" variant="outline" @click="addScreen('input')"><Plus /> Question</Button>
              <Button size="sm" variant="outline" @click="addScreen('menu')"><Plus /> Menu</Button>
              <Button size="sm" variant="outline" @click="addScreen('end')"><Plus /> Last screen</Button>
              <span class="flex-1" />
              <Button size="sm" variant="ghost" class="text-destructive" @click="remove"><Trash2 /> Delete {{ isUssd ? 'menu' : 'survey' }}</Button>
            </div>
          </div>

          <!-- The pretend phone -->
          <div class="sticky top-16">
            <div class="mx-auto w-72 rounded-[2.5rem] border-8 border-neutral-800 bg-neutral-900 p-3 shadow-lg dark:border-neutral-700">
              <div class="flex min-h-80 flex-col rounded-[1.75rem] bg-neutral-100 p-4 text-neutral-900 dark:bg-neutral-800 dark:text-neutral-100">
                <p class="mb-3 text-center text-xs text-neutral-500">{{ isUssd ? 'USSD' : 'SMS survey' }} preview</p>
                <template v-if="sim">
                  <div class="flex-1 rounded-lg bg-white p-3 text-sm whitespace-pre-wrap shadow-xs dark:bg-neutral-700">{{ sim.text }}</div>
                  <form v-if="!sim.end" class="mt-3 flex gap-2" @submit.prevent="simAnswer">
                    <input v-model="simInput" class="min-w-0 flex-1 rounded-md border border-neutral-300 bg-white px-2 py-1 text-sm dark:border-neutral-600 dark:bg-neutral-900" :placeholder="isUssd ? 'Reply' : 'Their SMS reply'" aria-label="Answer" autofocus />
                    <Button type="submit" size="sm" :loading="simBusy">Send</Button>
                  </form>
                  <p v-else class="mt-3 text-center text-xs text-neutral-500">The session ended.</p>
                </template>
                <div v-else class="flex flex-1 flex-col items-center justify-center gap-3 text-center text-sm text-neutral-500">
                  <Phone class="size-8" />
                  Try it as a customer would. Nothing is sent or charged.
                </div>
                <p v-if="simError" class="mt-2 text-xs text-red-600">{{ simError }}</p>
              </div>
            </div>
            <div class="mt-3 flex justify-center">
              <Button size="sm" variant="outline" :loading="simBusy && !sim" @click="simStart"><RotateCcw /> {{ sim ? 'Start again' : dirty ? 'Save and try it' : 'Try it' }}</Button>
            </div>
            <p v-if="sim" class="text-muted-foreground mt-2 text-center text-xs">Answers so far: {{ Object.entries(sim.session.answers).map(([k, v]) => `${k} = ${v}`).join(', ') || 'none' }}</p>
          </div>
        </div>
      </TabsContent>

      <TabsContent value="results">
        <div v-if="!results" class="grid gap-4 sm:grid-cols-4"><Skeleton v-for="i in 4" :key="i" class="h-28 rounded-xl" /></div>
        <template v-else>
          <div class="grid gap-4 sm:grid-cols-4">
            <Card v-for="s in [{ l: 'People', v: results.sessions }, { l: 'Finished', v: results.completed }, { l: 'Still answering', v: results.active }, { l: 'Gave up', v: results.abandoned }]" :key="s.l">
              <CardHeader><CardDescription>{{ s.l }}</CardDescription><CardTitle class="text-3xl tabular-nums">{{ formatNumber(s.v) }}</CardTitle></CardHeader>
            </Card>
          </div>
          <p v-if="!Object.keys(results.answers).length" class="text-muted-foreground mt-6 text-center text-sm">No answers yet.</p>
          <div class="mt-4 grid gap-4 lg:grid-cols-2">
            <Card v-for="(a, key) in results.answers" :key="key">
              <CardHeader>
                <CardTitle class="font-mono text-sm">{{ key }}</CardTitle>
                <CardDescription>{{ formatNumber(a.distinct_values) }} different {{ a.distinct_values === 1 ? 'answer' : 'answers' }}{{ a.distinct_values > 20 ? ' (the 20 commonest shown)' : '' }}</CardDescription>
              </CardHeader>
              <CardContent class="grid gap-2">
                <div v-for="t in a.top" :key="t.value" class="grid grid-cols-[1fr_auto] items-center gap-3 text-sm">
                  <div class="relative overflow-hidden rounded-md">
                    <div class="bg-primary/10 absolute inset-y-0 left-0" :style="{ width: `${(t.count / maxCount(a.top)) * 100}%` }" />
                    <span class="relative block truncate px-2 py-1">{{ t.value }}</span>
                  </div>
                  <span class="tabular-nums">{{ formatNumber(t.count) }}</span>
                </div>
              </CardContent>
            </Card>
          </div>
        </template>
      </TabsContent>

      <TabsContent value="people">
        <div class="mb-3 flex flex-wrap items-center justify-between gap-2">
          <NativeSelect v-model="peopleStatus" class="w-48" :options="[{ value: '', label: 'Everyone' }, { value: 'completed', label: 'Finished' }, { value: 'active', label: 'Still answering' }, { value: 'abandoned', label: 'Gave up' }]" />
          <Button size="sm" variant="outline" :disabled="!people.length" @click="downloadCsv">Download CSV</Button>
        </div>
        <DataTable :columns="peopleColumns" :rows="people" empty-title="Nobody yet">
          <template #cell-started_at="{ row }">{{ formatDate((row as FlowSession).started_at) }}</template>
          <template #cell-channel="{ row }">{{ (row as FlowSession).channel === 'ussd' ? 'USSD' : 'SMS' }}</template>
          <template #cell-status="{ row }"><Badge :variant="statusVariant((row as FlowSession).status)" class="capitalize">{{ (row as FlowSession).status }}</Badge></template>
          <template #cell-answers="{ row }">
            <span class="text-xs">{{ Object.entries((row as FlowSession).answers).map(([k, v]) => `${k}: ${v}`).join(' · ') || '—' }}</span>
          </template>
        </DataTable>
      </TabsContent>
    </TabsRoot>
  </template>

  <Dialog v-model:open="sendOpen" title="Send the survey" description="Each person gets the first question by SMS, then the next after each reply. Charged like any SMS.">
    <form id="survey-form" class="grid gap-4" @submit.prevent="sendSurvey">
      <Alert v-if="!replyOptions.length" variant="warning">Replies need a number to come back to: your own number, or a keyword on a shared shortcode. Create a keyword first.</Alert>
      <FormField v-else label="Replies come to" for="sv-reply"><NativeSelect id="sv-reply" v-model="survey.replyTo" :options="replyOptions" /></FormField>
      <FormField label="Phone numbers" for="sv-to" :hint="`${formatNumber(surveyRecipients.length)} ${surveyRecipients.length === 1 ? 'person' : 'people'}. One per line or comma-separated.`">
        <Textarea id="sv-to" v-model="survey.to" rows="4" placeholder="0712345678" />
      </FormField>
      <FormField v-if="groups.data.value.length" label="Add a group" for="sv-group">
        <NativeSelect id="sv-group" :model-value="''" :options="[{ value: '', label: 'Choose a group' }, ...groups.data.value.map((g) => ({ value: g.id, label: g.name }))]" @update:model-value="addGroup" />
      </FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="sendOpen = false">Cancel</Button>
      <Button type="submit" form="survey-form" :loading="sending" :disabled="!replyOptions.length || !surveyRecipients.length">Send</Button>
    </template>
  </Dialog>
</template>
