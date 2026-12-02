import { ApiError } from '@stemic/ui'
import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { api } from '../api'
import type { Me } from '../types'

/** Who is signed in and what they may do. */
export const useSession = defineStore('session', () => {
  const me = ref<Me | null>(null)
  const mustChangePassword = ref(false)
  const loaded = ref(false)
  /** Unread notifications, for the sidebar badge. */
  const unread = ref(0)

  const signedIn = computed(() => me.value !== null)
  const can = (permission: string) => me.value?.permissions.includes(permission) ?? false
  const displayName = computed(() => me.value?.client_name ?? '')
  const role = computed(() => (me.value?.actor.type === 'user' ? me.value.actor.role : 'api key'))

  /** Asks how many notifications are unread (quietly: a failure just keeps the old number). */
  async function refreshUnread(): Promise<void> {
    if (!me.value || !can('notifications:read')) return
    try {
      unread.value = (await api.get<{ unread: number }>('/v1/account/notifications/unread')).unread
    } catch {
      // The badge is a convenience; never interrupt the page for it.
    }
  }

  /** Loads the session from the stored token (if any). */
  async function load(): Promise<void> {
    if (!api.token) {
      me.value = null
      loaded.value = true
      return
    }
    try {
      me.value = await api.get<Me>('/v1/me')
      // /v1/me works on a temporary password; real pages don't.
      mustChangePassword.value = false
      try {
        await api.get('/v1/account')
      } catch (err) {
        if (err instanceof ApiError && err.status === 403 && err.message.includes('temporary password')) {
          mustChangePassword.value = true
        }
      }
    } catch {
      me.value = null
    } finally {
      loaded.value = true
    }
  }

  async function login(email: string, password: string): Promise<void> {
    const result = await api.post<{ token: string }>('/v1/auth/login', { email, password })
    api.token = result.token
    await load()
  }

  async function logout(): Promise<void> {
    try {
      await api.post('/v1/auth/logout')
    } catch {
      // already gone
    }
    api.token = null
    me.value = null
  }

  return { unread, refreshUnread, me, loaded, signedIn, mustChangePassword, can, displayName, role, load, login, logout }
})
