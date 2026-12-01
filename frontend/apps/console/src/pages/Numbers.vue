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
  DataTable,
  Dialog,
  FormField,
  Input,
  NativeSelect,
  PageHeader,
  type Column,
} from '@stemic/ui'
import { Pencil, Plus } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import type { Company, InboundNumber, UssdCode } from '../types'

/**
 * The numbers and codes Stemic rents from the networks, and which company
 * each belongs to: shortcodes and long numbers people text, and USSD codes
 * people dial.
 */
const companies = useResource(() => api.get<Company[]>('/admin/clients'), [] as Company[])
const numbers = useResource(() => api.get<InboundNumber[]>('/admin/inbound-numbers'), [] as InboundNumber[])
const codes = useResource(() => api.get<UssdCode[]>('/admin/ussd-codes'), [] as UssdCode[])
const companyName = (id: string | null) => (id ? (companies.data.value.find((c) => c.id === id)?.name ?? 'Unknown company') : null)
const companyOptions = computed(() => [{ value: '', label: 'Nobody yet' }, ...companies.data.value.map((c) => ({ value: c.id, label: c.name }))])
const numberOptions = computed(() => [{ value: '', label: 'Shared by every company' }, ...companies.data.value.map((c) => ({ value: c.id, label: c.name }))])

// ---- Numbers ----
const numberForm = reactive({ open: false, editing: false, number: '', kind: 'shortcode', clientId: '' })
function addNumber() {
  Object.assign(numberForm, { open: true, editing: false, number: '', kind: 'shortcode', clientId: '' })
}
function editNumber(n: InboundNumber) {
  Object.assign(numberForm, { open: true, editing: true, number: n.number, kind: n.kind, clientId: n.client_id ?? '' })
}
async function saveNumber() {
  const body = { number: numberForm.number.trim(), kind: numberForm.kind, client_id: numberForm.clientId || null }
  if (await run(() => api.post('/admin/inbound-numbers', body), 'Saved')) {
    numberForm.open = false
    void numbers.reload()
  }
}

// ---- USSD codes ----
const code = reactive({ open: false, editing: false, code: '', clientId: '' })
const moving = computed(() => {
  const current = codes.data.value.find((c) => c.code === code.code.trim())
  return code.editing && !!current && (current.client_id ?? '') !== code.clientId && !!current.flow_id
})
function addCode() {
  Object.assign(code, { open: true, editing: false, code: '*384*', clientId: '' })
}
function editCode(c: UssdCode) {
  Object.assign(code, { open: true, editing: true, code: c.code, clientId: c.client_id ?? '' })
}
async function saveCode() {
  if (await run(() => api.post('/admin/ussd-codes', { code: code.code.trim(), client_id: code.clientId || null }), 'Saved')) {
    code.open = false
    void codes.reload()
  }
}

const numberColumns: Column[] = [
  { key: 'number', label: 'Number' },
  { key: 'kind', label: 'Kind' },
  { key: 'client_id', label: 'Belongs to' },
  { key: 'actions', label: '', align: 'right' },
]
const codeColumns: Column[] = [
  { key: 'code', label: 'Code' },
  { key: 'client_id', label: 'Company' },
  { key: 'flow_id', label: 'Menu' },
  { key: 'actions', label: '', align: 'right' },
]
</script>

<template>
  <PageHeader title="Numbers and codes" description="Shortcodes, long numbers and USSD codes rented from the networks, and who each belongs to." />

  <div class="grid gap-4 xl:grid-cols-2">
    <Card>
      <CardHeader class="flex flex-row items-start justify-between gap-2">
        <div class="grid gap-1">
          <CardTitle>SMS numbers</CardTitle>
          <CardDescription>Where people text in. A shared shortcode routes replies by keyword; a dedicated one sends everything to its company.</CardDescription>
        </div>
        <Button size="sm" variant="outline" @click="addNumber"><Plus /> Add number</Button>
      </CardHeader>
      <CardContent>
        <Alert v-if="numbers.error.value" variant="destructive">{{ numbers.error.value }}</Alert>
        <DataTable v-else :columns="numberColumns" :rows="numbers.data.value" row-key="number" :loading="numbers.loading.value" empty-title="No numbers yet">
          <template #cell-number="{ row }"><span class="font-mono">{{ (row as InboundNumber).number }}</span></template>
          <template #cell-kind="{ row }"><Badge variant="secondary">{{ (row as InboundNumber).kind === 'shortcode' ? 'Shortcode' : 'Long number' }}</Badge></template>
          <template #cell-client_id="{ row }">
            <RouterLink v-if="(row as InboundNumber).client_id" :to="{ name: 'company', params: { id: (row as InboundNumber).client_id! } }" class="hover:underline">{{ companyName((row as InboundNumber).client_id) }}</RouterLink>
            <span v-else class="text-muted-foreground">Shared</span>
          </template>
          <template #cell-actions="{ row }"><Button size="sm" variant="ghost" @click="editNumber(row as InboundNumber)"><Pencil /> Change</Button></template>
        </DataTable>
      </CardContent>
    </Card>

    <Card>
      <CardHeader class="flex flex-row items-start justify-between gap-2">
        <div class="grid gap-1">
          <CardTitle>USSD codes</CardTitle>
          <CardDescription>What people dial. The company then picks which of its USSD menus answers.</CardDescription>
        </div>
        <Button size="sm" variant="outline" @click="addCode"><Plus /> Add code</Button>
      </CardHeader>
      <CardContent>
        <Alert v-if="codes.error.value" variant="destructive">{{ codes.error.value }}</Alert>
        <DataTable v-else :columns="codeColumns" :rows="codes.data.value" row-key="code" :loading="codes.loading.value" empty-title="No USSD codes yet">
          <template #cell-code="{ row }"><span class="font-mono">{{ (row as UssdCode).code }}</span></template>
          <template #cell-client_id="{ row }">
            <RouterLink v-if="(row as UssdCode).client_id" :to="{ name: 'company', params: { id: (row as UssdCode).client_id! } }" class="hover:underline">{{ companyName((row as UssdCode).client_id) }}</RouterLink>
            <span v-else class="text-muted-foreground">Not given out</span>
          </template>
          <template #cell-flow_id="{ row }">
            <Badge :variant="(row as UssdCode).flow_id ? 'success' : 'secondary'">{{ (row as UssdCode).flow_id ? 'Answering' : 'No menu' }}</Badge>
          </template>
          <template #cell-actions="{ row }"><Button size="sm" variant="ghost" @click="editCode(row as UssdCode)"><Pencil /> Change</Button></template>
        </DataTable>
      </CardContent>
    </Card>
  </div>

  <Dialog v-model:open="numberForm.open" :title="numberForm.editing ? `Change ${numberForm.number}` : 'Add a number'">
    <form id="number-form" class="grid gap-4" @submit.prevent="saveNumber">
      <FormField v-if="!numberForm.editing" label="Number" for="n-number" required hint="A shortcode like 22555, or a phone number.">
        <Input id="n-number" v-model="numberForm.number" required class="font-mono" />
      </FormField>
      <FormField label="Kind" for="n-kind">
        <NativeSelect id="n-kind" v-model="numberForm.kind" :options="[{ value: 'shortcode', label: 'Shortcode' }, { value: 'longcode', label: 'Long number' }]" />
      </FormField>
      <FormField label="Belongs to" for="n-client"><NativeSelect id="n-client" v-model="numberForm.clientId" :options="numberOptions" /></FormField>
    </form>
    <template #footer>
      <Button variant="outline" @click="numberForm.open = false">Cancel</Button>
      <Button type="submit" form="number-form">Save</Button>
    </template>
  </Dialog>

  <Dialog v-model:open="code.open" :title="code.editing ? `Change ${code.code}` : 'Add a USSD code'">
    <form id="code-form" class="grid gap-4" @submit.prevent="saveCode">
      <FormField v-if="!code.editing" label="Code" for="u-code" required hint="Like *384*12#">
        <Input id="u-code" v-model="code.code" required class="font-mono" />
      </FormField>
      <FormField label="Company" for="u-client"><NativeSelect id="u-client" v-model="code.clientId" :options="companyOptions" /></FormField>
      <Alert v-if="moving" variant="warning">Moving it to another company clears the menu now answering on it.</Alert>
    </form>
    <template #footer>
      <Button variant="outline" @click="code.open = false">Cancel</Button>
      <Button type="submit" form="code-form">Save</Button>
    </template>
  </Dialog>
</template>
