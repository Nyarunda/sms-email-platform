<script setup lang="ts">
import { AppShell, Badge, DropdownMenuItem, type NavGroup } from '@stemic/ui'
import { BadgeDollarSign, Building2, ClipboardCheck, Coins, FileText, Hash, LayoutDashboard, ScrollText, Search, Server, UserCog, Users } from 'lucide-vue-next'
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import { useStaffSession } from '../stores/session'

const session = useStaffSession()
const router = useRouter()

const nav = computed<NavGroup[]>(() => [
  { items: [{ title: 'Overview', to: '/', icon: LayoutDashboard }] },
  {
    label: 'Customers',
    items: [
      { title: 'Companies', to: '/companies', icon: Building2 },
      { title: 'Reviews', to: '/reviews', icon: ClipboardCheck },
      { title: 'Find messages', to: '/find', icon: Search },
      { title: 'Invoices', to: '/invoices', icon: FileText },
    ],
  },
  {
    label: 'Platform',
    items: [
      { title: 'Pricing', to: '/pricing', icon: BadgeDollarSign },
      { title: 'Providers', to: '/providers', icon: Server },
      { title: 'Numbers and codes', to: '/numbers', icon: Hash },
      ...(session.isSenior
        ? [
            { title: 'Premium SMS', to: '/premium', icon: Coins },
            { title: 'Staff', to: '/staff', icon: Users },
            { title: 'Audit log', to: '/audit-log', icon: ScrollText },
          ]
        : []),
    ],
  },
  { label: 'You', items: [{ title: 'Your account', to: '/account', icon: UserCog }] },
])

async function signOut() {
  await session.logout()
  await router.push({ name: 'login' })
}
</script>

<template>
  <AppShell
    brand="Stemic Console"
    :nav="nav"
    :user-name="session.me?.name ?? ''"
    :user-email="session.me?.email"
    @sign-out="signOut"
  >
    <template #header-actions>
      <RouterLink v-if="session.me && !session.me.two_factor_enabled" :to="{ name: 'account' }">
        <Badge variant="warning">Two-factor login is off: set it up</Badge>
      </RouterLink>
    </template>
    <template #user-menu>
      <DropdownMenuItem @select="router.push({ name: 'account' })"><UserCog aria-hidden="true" /> Your account</DropdownMenuItem>
    </template>
    <RouterView />
  </AppShell>
</template>
