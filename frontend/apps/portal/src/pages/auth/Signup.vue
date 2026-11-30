<script setup lang="ts">
import { Alert, Button, FormField, Input } from '@stemic/ui'
import { reactive, ref } from 'vue'
import { api } from '../../api'
import AuthLayout from '../../layouts/AuthLayout.vue'

const form = reactive({ company_name: '', owner_name: '', email: '', password: '' })
const error = ref<string | null>(null)
const sent = ref(false)
const busy = ref(false)

async function submit() {
  error.value = null
  if (form.password.length < 12) {
    error.value = 'Use at least 12 characters for your password.'
    return
  }
  busy.value = true
  try {
    await api.post('/v1/signup', { ...form, email: form.email.trim() })
    sent.value = true
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
}

async function resend() {
  try {
    await api.post('/v1/signup/resend', { email: form.email.trim() })
  } catch {
    // The answer is the same either way (no account enumeration).
  }
}
</script>

<template>
  <AuthLayout panel-title="Welcome" panel-text="Start sending in minutes"
    :title="sent ? 'Check your email' : 'Create your account'"
    :description="sent ? undefined : 'Send SMS and email in minutes. Free credits to start.'"
  >
    <div v-if="sent" class="grid gap-4 text-sm">
      <p>
        We sent a link to <strong>{{ form.email }}</strong>. Open it to activate your account, then sign in.
      </p>
      <Button variant="outline" @click="resend">Send the link again</Button>
    </div>
    <form v-else class="grid gap-4" @submit.prevent="submit">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <FormField label="Company name" for="company" required>
        <Input id="company" v-model="form.company_name" required autocomplete="organization" />
      </FormField>
      <FormField label="Your name" for="name" required>
        <Input id="name" v-model="form.owner_name" required autocomplete="name" />
      </FormField>
      <FormField label="Work email" for="email" required>
        <Input id="email" v-model="form.email" type="email" required autocomplete="username" />
      </FormField>
      <FormField label="Password" for="password" hint="At least 12 characters." required>
        <Input id="password" v-model="form.password" type="password" required autocomplete="new-password" />
      </FormField>
      <Button type="submit" class="w-full" :loading="busy">Create account</Button>
    </form>
    <template #footer>
      Already have an account? <RouterLink to="/login" class="text-primary">Sign in</RouterLink>
    </template>
  </AuthLayout>
</template>
