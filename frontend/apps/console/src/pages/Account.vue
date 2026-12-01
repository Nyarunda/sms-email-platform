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
  FormField,
  Input,
  PageHeader,
  toast,
} from '@stemic/ui'
import { Copy, ShieldCheck } from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { api } from '../api'
import { useStaffSession } from '../stores/session'

/** Your own staff account: password and two-factor login. */
const session = useStaffSession()
const roleName: Record<string, string> = { owner: 'Owner', sub_admin: 'Sub-admin', account_manager: 'Account manager' }

// ---- Password ----
const pw = reactive({ current: '', next: '', again: '' })
const pwBusy = ref(false)
const pwError = ref<string | null>(null)
async function changePassword() {
  pwError.value = null
  if (pw.next.length < 12) return void (pwError.value = 'The new password needs at least 12 characters.')
  if (pw.next !== pw.again) return void (pwError.value = "The two new passwords don't match.")
  pwBusy.value = true
  try {
    await api.post('/admin/auth/change-password', { current_password: pw.current, new_password: pw.next })
    toast.success('Password changed. Your other sessions were signed out.')
    pw.current = pw.next = pw.again = ''
    await session.load()
  } catch (err) {
    pwError.value = err instanceof Error ? err.message : String(err)
  } finally {
    pwBusy.value = false
  }
}

// ---- Two-factor login ----
const enrolmentCode = ref('')
const setup = ref<{ secret: string; otpauth_uri: string } | null>(null)
const code = ref('')
const tfBusy = ref(false)
const tfError = ref<string | null>(null)
/** The secret in groups of four, easier to type into an authenticator app. */
const grouped = computed(() => setup.value?.secret.replace(/(.{4})/g, '$1 ').trim() ?? '')

async function startSetup() {
  tfError.value = null
  tfBusy.value = true
  try {
    const body = enrolmentCode.value.trim() ? { enrolment_code: enrolmentCode.value.trim() } : undefined
    setup.value = await api.post<{ secret: string; otpauth_uri: string }>('/admin/auth/2fa/setup', body)
  } catch (err) {
    tfError.value = err instanceof Error ? err.message : String(err)
  } finally {
    tfBusy.value = false
  }
}
async function confirmSetup() {
  tfError.value = null
  tfBusy.value = true
  try {
    await api.post('/admin/auth/2fa/confirm', { code: code.value.trim() })
    toast.success('Two-factor login is on. Use a code from your app each time you sign in.')
    setup.value = null
    code.value = ''
    await session.load()
  } catch (err) {
    tfError.value = err instanceof Error ? err.message : String(err)
  } finally {
    tfBusy.value = false
  }
}
async function copySecret() {
  if (!setup.value) return
  await navigator.clipboard.writeText(setup.value.secret)
  toast.success('Key copied')
}
</script>

<template>
  <PageHeader title="Your account" :description="session.me ? `${session.me.email} · ${roleName[session.me.role] ?? session.me.role}` : undefined" />

  <Alert v-if="session.me?.must_change_password" variant="warning" class="mb-4">
    You're using a temporary password. Choose your own below to open the rest of the console.
  </Alert>

  <div class="grid gap-4 lg:grid-cols-2">
    <Card>
      <CardHeader>
        <CardTitle>Password</CardTitle>
        <CardDescription>At least 12 characters. Changing it signs out your other sessions.</CardDescription>
      </CardHeader>
      <CardContent>
        <form class="grid gap-4" @submit.prevent="changePassword">
          <Alert v-if="pwError" variant="destructive">{{ pwError }}</Alert>
          <FormField label="Current password" for="pw-current"><Input id="pw-current" v-model="pw.current" type="password" autocomplete="current-password" required /></FormField>
          <FormField label="New password" for="pw-new"><Input id="pw-new" v-model="pw.next" type="password" autocomplete="new-password" required /></FormField>
          <FormField label="New password again" for="pw-again"><Input id="pw-again" v-model="pw.again" type="password" autocomplete="new-password" required /></FormField>
          <div><Button type="submit" :loading="pwBusy">Change password</Button></div>
        </form>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle class="flex items-center gap-2">
          Two-factor login
          <Badge :variant="session.me?.two_factor_enabled ? 'success' : 'warning'">{{ session.me?.two_factor_enabled ? 'On' : 'Off' }}</Badge>
        </CardTitle>
        <CardDescription>A 6-digit code from an authenticator app (Google Authenticator, Microsoft Authenticator, 1Password…) at every sign-in.</CardDescription>
      </CardHeader>
      <CardContent class="grid gap-4">
        <Alert v-if="tfError" variant="destructive">{{ tfError }}</Alert>

        <p v-if="session.me?.two_factor_enabled" class="flex items-center gap-2 text-sm">
          <ShieldCheck class="text-success size-4" /> Your account is protected. Lost your phone? Ask an owner or sub-admin to reset it.
        </p>

        <template v-else-if="!setup">
          <FormField label="Enrolment code" for="enrol" hint="Only if the person who created your account gave you one.">
            <Input id="enrol" v-model="enrolmentCode" placeholder="en_…" autocomplete="off" />
          </FormField>
          <div><Button :loading="tfBusy" @click="startSetup">Set up two-factor login</Button></div>
        </template>

        <form v-else class="grid gap-4" @submit.prevent="confirmSetup">
          <ol class="text-muted-foreground grid list-decimal gap-1 pl-5 text-sm">
            <li>In your authenticator app, add an account and choose <strong class="text-foreground">Enter a setup key</strong>.</li>
            <li>Type this key (time-based). On the phone itself you can <a :href="setup.otpauth_uri" class="text-foreground underline">open it in the app</a> instead.</li>
            <li>Enter the 6-digit code the app shows.</li>
          </ol>
          <div class="bg-muted flex items-center gap-2 rounded-md border p-3 font-mono text-sm tracking-wider">
            <span class="flex-1 break-all">{{ grouped }}</span>
            <Button type="button" size="icon-sm" variant="ghost" aria-label="Copy key" @click="copySecret"><Copy /></Button>
          </div>
          <FormField label="Code from the app" for="tf-code">
            <Input id="tf-code" v-model="code" inputmode="numeric" autocomplete="one-time-code" maxlength="6" placeholder="123456" required />
          </FormField>
          <div class="flex gap-2">
            <Button type="submit" :loading="tfBusy">Turn on</Button>
            <Button type="button" variant="ghost" @click="setup = null">Cancel</Button>
          </div>
        </form>
      </CardContent>
    </Card>
  </div>
</template>
