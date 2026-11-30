<script setup lang="ts">
import { Button, Card, CardContent, CardDescription, CardHeader, CardTitle, FormField, formatDate, Input, PageHeader, toast } from '@stemic/ui'
import { reactive, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Account } from '../types'

const session = useSession()
const router = useRouter()
const account = useResource(() => api.get<Account>('/v1/account'), null as Account | null)
const alerts = reactive({ sms_warning_at: 0, sms_critical_at: 0, email_warning_at: 0, email_critical_at: 0 })
watch(
  () => account.data.value,
  (a) => {
    if (a) Object.assign(alerts, { sms_warning_at: a.sms_warning_at, sms_critical_at: a.sms_critical_at, email_warning_at: a.email_warning_at, email_critical_at: a.email_critical_at })
  },
)
async function saveAlerts() {
  const body = Object.fromEntries(Object.entries(alerts).map(([k, v]) => [k, Number(v)]))
  for (const [name, warning, critical] of [
    ['SMS', body.sms_warning_at, body.sms_critical_at],
    ['Email', body.email_warning_at, body.email_critical_at],
  ] as const) {
    if ((critical ?? 0) >= (warning ?? 0)) {
      toast.error(`${name}: the critical level must be lower than the warning level.`)
      return
    }
  }
  if (await run(() => api.put('/v1/account/alerts', body), 'Alert levels saved')) void account.reload()
}

const password = reactive({ current: '', next: '' })
const changing = ref(false)
async function changePassword() {
  changing.value = true
  const done = await run(() => api.post('/v1/auth/change-password', { current_password: password.current, new_password: password.next }))
  changing.value = false
  if (done !== undefined) {
    await session.logout()
    toast.success('Password changed. Please sign in again.')
    await router.push({ name: 'login' })
  }
}
</script>

<template>
  <PageHeader title="Settings" />
  <div class="grid gap-4 lg:grid-cols-2">
    <Card>
      <CardHeader>
        <CardTitle>Company</CardTitle>
        <CardDescription>Contact Stemic support to change these.</CardDescription>
      </CardHeader>
      <CardContent v-if="account.data.value">
        <dl class="grid grid-cols-[auto_1fr] gap-x-6 gap-y-3 text-sm">
          <dt class="text-muted-foreground">Name</dt><dd>{{ account.data.value.name }}</dd>
          <dt class="text-muted-foreground">Contact email</dt><dd>{{ account.data.value.contact_email }}</dd>
          <dt class="text-muted-foreground">Account number</dt><dd class="font-mono">{{ account.data.value.account_number }}</dd>
          <dt class="text-muted-foreground">Billing</dt><dd class="capitalize">{{ account.data.value.billing_mode }}</dd>
          <dt class="text-muted-foreground">Default sender ID</dt><dd>{{ account.data.value.sender_id ?? 'Platform default' }}</dd>
          <dt class="text-muted-foreground">Customer since</dt><dd>{{ formatDate(account.data.value.created_at) }}</dd>
        </dl>
      </CardContent>
    </Card>

    <Card v-if="session.can('account:settings')">
      <CardHeader>
        <CardTitle>Low-balance alerts</CardTitle>
        <CardDescription>We email you when credits fall to these levels.</CardDescription>
      </CardHeader>
      <CardContent>
        <form class="grid gap-4 sm:grid-cols-2" @submit.prevent="saveAlerts">
          <FormField label="SMS: warning at" for="a1"><Input id="a1" v-model="alerts.sms_warning_at" type="number" min="0" /></FormField>
          <FormField label="SMS: critical at" for="a2"><Input id="a2" v-model="alerts.sms_critical_at" type="number" min="0" /></FormField>
          <FormField label="Email: warning at" for="a3"><Input id="a3" v-model="alerts.email_warning_at" type="number" min="0" /></FormField>
          <FormField label="Email: critical at" for="a4"><Input id="a4" v-model="alerts.email_critical_at" type="number" min="0" /></FormField>
          <div class="sm:col-span-2"><Button type="submit">Save</Button></div>
        </form>
      </CardContent>
    </Card>

    <Card v-if="session.me?.actor.type === 'user'">
      <CardHeader>
        <CardTitle>Your password</CardTitle>
        <CardDescription>You'll be signed out everywhere and sign in again.</CardDescription>
      </CardHeader>
      <CardContent>
        <form class="grid gap-4" @submit.prevent="changePassword">
          <FormField label="Current password" for="p1"><Input id="p1" v-model="password.current" type="password" autocomplete="current-password" required /></FormField>
          <FormField label="New password" for="p2" hint="At least 12 characters."><Input id="p2" v-model="password.next" type="password" autocomplete="new-password" required /></FormField>
          <div><Button type="submit" :loading="changing">Change password</Button></div>
        </form>
      </CardContent>
    </Card>
  </div>
</template>
