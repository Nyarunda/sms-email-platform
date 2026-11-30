import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { api } from '../api'
import type { StaffMe } from '../types'

export const useStaffSession = defineStore('staff-session', () => {
  const me = ref<StaffMe | null>(null)
  const loaded = ref(false)
  const signedIn = computed(() => me.value !== null)
  const isOwner = computed(() => me.value?.role === 'owner')
  const isSenior = computed(() => me.value?.role === 'owner' || me.value?.role === 'sub_admin')

  async function load(): Promise<void> {
    try {
      me.value = api.token ? await api.get<StaffMe>('/admin/me') : null
    } catch {
      me.value = null
    } finally {
      loaded.value = true
    }
  }

  async function login(email: string, password: string, code?: string): Promise<void> {
    const body: Record<string, string> = { email, password }
    if (code) body.code = code
    const result = await api.post<{ token: string }>('/admin/auth/login', body)
    api.token = result.token
    await load()
  }

  async function logout(): Promise<void> {
    try {
      await api.post('/admin/auth/logout')
    } catch {
      // already gone
    }
    api.token = null
    me.value = null
  }

  return { me, loaded, signedIn, isOwner, isSenior, load, login, logout }
})
