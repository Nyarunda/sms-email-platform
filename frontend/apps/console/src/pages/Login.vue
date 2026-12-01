<script setup lang="ts">
import { Alert, AuthLayout, Button, FormField, Input } from '@stemic/ui'
import { ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useStaffSession } from '../stores/session'

const session = useStaffSession()
const router = useRouter()
const route = useRoute()
const email = ref('')
const password = ref('')
const code = ref('')
const error = ref<string | null>(route.query.expired ? 'Your session ended. Please sign in again.' : null)
const busy = ref(false)

async function submit() {
  error.value = null
  busy.value = true
  try {
    await session.login(email.value.trim(), password.value, code.value.trim() || undefined)
    const next = typeof route.query.next === 'string' && route.query.next.startsWith('/') && !route.query.next.startsWith('//') ? route.query.next : '/'
    await router.replace(next)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <AuthLayout panel-title="Stemic Console" panel-text="For Stemic staff only" title="Staff sign in" description="Every action in the console is logged.">
    <form class="grid gap-4" @submit.prevent="submit">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <FormField label="Email address" for="email"><Input id="email" v-model="email" type="email" placeholder="you@stemic.co.ke" autocomplete="username" required autofocus /></FormField>
      <FormField label="Password" for="password"><Input id="password" v-model="password" type="password" placeholder="••••••••" autocomplete="current-password" required /></FormField>
      <FormField label="Authenticator code" for="code" hint="The 6 digits from your authenticator app, once two-factor login is on.">
        <Input id="code" v-model="code" inputmode="numeric" autocomplete="one-time-code" maxlength="6" placeholder="123456" />
      </FormField>
      <Button type="submit" class="w-full" :loading="busy">Sign in</Button>
    </form>
  </AuthLayout>
</template>
