<script setup lang="ts">
import { Alert, Button, Card, CardContent, CardDescription, CardHeader, CardTitle, FormField, Input, ThemeToggle } from '@stemic/ui'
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
    await router.replace({ name: 'overview' })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="bg-muted/40 relative flex min-h-svh items-center justify-center p-6">
    <div class="absolute top-4 right-4"><ThemeToggle /></div>
    <Card class="w-full max-w-sm">
      <CardHeader class="text-center">
        <CardTitle class="text-xl">Stemic staff console</CardTitle>
        <CardDescription>For Stemic staff only. Every action is logged.</CardDescription>
      </CardHeader>
      <CardContent>
        <form class="grid gap-4" @submit.prevent="submit">
          <Alert v-if="error" variant="destructive">{{ error }}</Alert>
          <FormField label="Email" for="email"><Input id="email" v-model="email" type="email" autocomplete="username" required autofocus /></FormField>
          <FormField label="Password" for="password"><Input id="password" v-model="password" type="password" autocomplete="current-password" required /></FormField>
          <FormField label="Authenticator code" for="code" hint="The 6 digits from your authenticator app, once two-factor login is on.">
            <Input id="code" v-model="code" inputmode="numeric" autocomplete="one-time-code" maxlength="6" />
          </FormField>
          <Button type="submit" class="w-full" :loading="busy">Sign in</Button>
        </form>
      </CardContent>
    </Card>
  </div>
</template>
