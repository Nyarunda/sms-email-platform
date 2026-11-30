<script setup lang="ts">
import { AppShell, Badge, type NavGroup } from '@stemic/ui'
import { Building2, LayoutDashboard } from 'lucide-vue-next'
import { useRouter } from 'vue-router'
import { useStaffSession } from '../stores/session'

const session = useStaffSession()
const router = useRouter()

const nav: NavGroup[] = [
  { items: [{ title: 'Overview', to: '/', icon: LayoutDashboard }] },
  { label: 'Customers', items: [{ title: 'Companies', to: '/companies', icon: Building2 }] },
]

async function signOut() {
  await session.logout()
  await router.push({ name: 'login' })
}
</script>

<template>
  <AppShell
    brand="Stemic"
    brand-subtitle="Staff console"
    :nav="nav"
    :user-name="session.me?.name ?? ''"
    :user-detail="session.me?.email"
    @sign-out="signOut"
  >
    <template #header>
      <Badge v-if="session.me && !session.me.two_factor_enabled" variant="warning">Two-factor login is off for your account</Badge>
    </template>
    <RouterView />
  </AppShell>
</template>
