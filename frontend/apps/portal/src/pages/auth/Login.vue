<script setup lang="ts">
import { Alert, Button, FormField, Input } from '@stemic/ui'
import { ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import AuthLayout from '../../layouts/AuthLayout.vue'
import { useSession } from '../../stores/session'

const session = useSession()
const router = useRouter()
const route = useRoute()
const email = ref('')
const password = ref('')
const error = ref<string | null>(route.query.expired ? 'Your session ended. Please sign in again.' : null)
const busy = ref(false)

/** Only follow "next" to a page inside this app. */
function nextPage(): string {
  const next = route.query.next
  return typeof next === 'string' && next.startsWith('/') && !next.startsWith('//') ? next : '/dashboard'
}

async function submit() {
  error.value = null
  busy.value = true
  try {
    await session.login(email.value.trim(), password.value)
    await router.replace(session.mustChangePassword ? { name: 'change-password' } : nextPage())
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <AuthLayout panel-title="Hello again" panel-text="Sign in to continue" title="Sign in" description="Welcome back. Enter your email and password to get to your messages and credits.">
    <form class="grid gap-4" @submit.prevent="submit">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <FormField label="Email address" for="email">
        <Input id="email" v-model="email" type="email" placeholder="you@example.com" autocomplete="username" required autofocus />
      </FormField>
      <FormField label="Password" for="password">
        <Input id="password" v-model="password" type="password" placeholder="••••••••" autocomplete="current-password" required />
      </FormField>
      <Button type="submit" class="w-full" :loading="busy">Sign in</Button>
    </form>
    <template #footer>
      New to Stemic? <RouterLink to="/signup" class="text-primary">Create an account</RouterLink>
    </template>
  </AuthLayout>
</template>
