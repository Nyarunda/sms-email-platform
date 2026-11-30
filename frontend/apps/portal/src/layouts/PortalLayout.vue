<script setup lang="ts">
import { AppShell, DropdownMenuItem, type NavGroup, type NavItem } from '@stemic/ui'
import {
  FileText,
  KeyRound,
  LayoutDashboard,
  ListChecks,
  Receipt,
  Send,
  Settings,
  UserCog,
  Users,
  UsersRound,
  Wallet,
} from 'lucide-vue-next'
import { computed } from 'vue'
import { useRouter } from 'vue-router'
import { allowed } from '../router'
import { useSession } from '../stores/session'

const session = useSession()
const router = useRouter()

type PortalItem = NavItem & { permission?: string }
const all: { label?: string; items: PortalItem[] }[] = [
  { items: [{ title: 'Dashboard', to: '/', icon: LayoutDashboard }] },
  {
    label: 'Messaging',
    items: [
      { title: 'Send', to: '/send', icon: Send, permission: 'sms:send|email:send' },
      { title: 'Messages', to: '/messages', icon: ListChecks, permission: 'batches:read' },
    ],
  },
  {
    label: 'Audience',
    items: [
      { title: 'Contacts', to: '/contacts', icon: Users, permission: 'contacts:manage' },
      { title: 'Groups', to: '/groups', icon: UsersRound, permission: 'contacts:manage' },
      { title: 'Templates', to: '/templates', icon: FileText, permission: 'templates:manage' },
    ],
  },
  {
    label: 'Billing',
    items: [
      { title: 'Buy credits', to: '/billing/buy', icon: Wallet, permission: 'topups:create' },
      { title: 'Statement', to: '/billing/statement', icon: Receipt, permission: 'transactions:read' },
    ],
  },
  {
    label: 'Account',
    items: [
      { title: 'Team', to: '/team', icon: UserCog, permission: 'users:manage' },
      { title: 'API keys', to: '/developers/api-keys', icon: KeyRound, permission: 'api_keys:manage' },
      { title: 'Settings', to: '/settings', icon: Settings },
    ],
  },
]

const nav = computed<NavGroup[]>(() =>
  all
    .map((group) => ({ ...group, items: group.items.filter((item) => allowed(item.permission, session.can)) }))
    .filter((group) => group.items.length > 0),
)

async function signOut() {
  await session.logout()
  await router.push({ name: 'login' })
}
</script>

<template>
  <AppShell
    brand="Stemic"
    brand-subtitle="Messaging"
    :nav="nav"
    :user-name="session.displayName"
    :user-detail="session.role"
    @sign-out="signOut"
  >
    <template #user-menu>
      <DropdownMenuItem @select="router.push({ name: 'settings' })"><Settings aria-hidden="true" /> Settings</DropdownMenuItem>
    </template>
    <RouterView />
  </AppShell>
</template>
