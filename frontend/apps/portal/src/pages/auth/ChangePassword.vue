<script setup lang="ts">
import { Alert, Button, FormField, Input, toast } from '@stemic/ui'
import { ref } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../../api'
import AuthLayout from '../../layouts/AuthLayout.vue'
import { useSession } from '../../stores/session'

const session = useSession()
const router = useRouter()
const current = ref('')
const next = ref('')
const repeat = ref('')
const error = ref<string | null>(null)
const busy = ref(false)

async function submit() {
  error.value = null
  if (next.value !== repeat.value) {
    error.value = 'The new passwords don\'t match.'
    return
  }
  busy.value = true
  try {
    await api.post('/v1/auth/change-password', { current_password: current.value, new_password: next.value })
    // Changing the password ends every session: sign in again.
    await session.logout()
    toast.success('Password changed. Please sign in with your new password.')
    await router.replace({ name: 'login' })
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <AuthLayout panel-title="One more step" panel-text="Choose your own password" title="Choose a new password" description="You signed in with a temporary password. Pick your own to continue.">
    <form class="grid gap-4" @submit.prevent="submit">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <FormField label="Temporary password" for="current">
        <Input id="current" v-model="current" type="password" autocomplete="current-password" required />
      </FormField>
      <FormField label="New password" for="new" hint="At least 12 characters.">
        <Input id="new" v-model="next" type="password" autocomplete="new-password" required />
      </FormField>
      <FormField label="Repeat new password" for="repeat">
        <Input id="repeat" v-model="repeat" type="password" autocomplete="new-password" required />
      </FormField>
      <Button type="submit" class="w-full" :loading="busy">Save password</Button>
    </form>
  </AuthLayout>
</template>
