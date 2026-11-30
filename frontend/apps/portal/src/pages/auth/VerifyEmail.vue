<script setup lang="ts">
import { Alert, Button } from '@stemic/ui'
import { onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api } from '../../api'
import AuthLayout from '../../layouts/AuthLayout.vue'

const route = useRoute()
const router = useRouter()
const state = ref<'working' | 'done' | 'failed'>('working')
const error = ref('')

onMounted(async () => {
  const token = typeof route.query.token === 'string' ? route.query.token : ''
  // Take the token out of the address bar and history straight away.
  void router.replace({ name: 'verify-email' })
  if (!token) {
    state.value = 'failed'
    error.value = 'This link is incomplete.'
    return
  }
  try {
    await api.post('/v1/signup/verify', { token })
    state.value = 'done'
  } catch (err) {
    state.value = 'failed'
    error.value = err instanceof Error ? err.message : String(err)
  }
})
</script>

<template>
  <AuthLayout panel-title="Almost there" panel-text="Confirming your email" title="Confirming your email">
    <p v-if="state === 'working'" class="text-muted-foreground text-sm">One moment…</p>
    <div v-else-if="state === 'done'" class="grid gap-4">
      <Alert>Your email is confirmed and your account is ready.</Alert>
      <Button class="w-full" @click="router.push({ name: 'login' })">Sign in</Button>
    </div>
    <div v-else class="grid gap-4">
      <Alert variant="destructive">{{ error }}</Alert>
      <Button variant="outline" class="w-full" @click="router.push({ name: 'signup' })">Get a new link</Button>
    </div>
  </AuthLayout>
</template>
