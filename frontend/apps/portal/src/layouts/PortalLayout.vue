<script setup lang="ts">
import { AppShell, DropdownMenuItem, type NavGroup, type NavItem } from '@stemic/ui'
import {
  BarChart3,
  Bell,
  CalendarClock,
  CircleUser,
  CreditCard,
  FileText,
  Inbox,
  KeyRound,
  LayoutDashboard,
  ListChecks,
  MessageCircle,
  MessageSquareText,
  PhoneCall,
  Receipt,
  Send,
  Settings,
  UserCog,
  Users,
  UsersRound,
  Wallet,
} from 'lucide-vue-next'
import { computed, onBeforeUnmount, onMounted, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { allowed } from '../router'
import { useSession } from '../stores/session'

const session = useSession()
const router = useRouter()
const route = useRoute()

// The unread badge: on load, on every page change, and every minute.
onMounted(() => void session.refreshUnread())
watch(() => route.fullPath, () => void session.refreshUnread())
const unreadTimer = setInterval(() => void session.refreshUnread(), 60_000)
onBeforeUnmount(() => clearInterval(unreadTimer))

type PortalItem = NavItem & { permission?: string }
const all: { label?: string; items: PortalItem[] }[] = [
  { items: [{ title: 'Dashboard', to: '/', icon: LayoutDashboard }] },
  {
    label: 'Messaging',
    items: [
      { title: 'Send', to: '/send', icon: Send, permission: 'sms:send|email:send' },
      { title: 'Messages', to: '/messages', icon: ListChecks, permission: 'batches:read' },
      { title: 'Scheduled', to: '/scheduled', icon: CalendarClock, permission: 'batches:read' },
      { title: 'WhatsApp', to: '/whatsapp', icon: MessageCircle, permission: 'whatsapp:send' },
    ],
  },
  {
    label: 'Two-way',
    items: [
      { title: 'Inbox', to: '/inbox', icon: Inbox, permission: 'batches:read' },
      { title: 'Keywords', to: '/keywords', icon: MessageSquareText, permission: 'contacts:manage' },
      { title: 'USSD and surveys', to: '/flows', icon: PhoneCall, permission: 'batches:read' },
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
      { title: 'Usage', to: '/usage', icon: BarChart3, permission: 'stats:read' },
    ],
  },
  {
    label: 'Account',
    items: [
      { title: 'Notifications', to: '/notifications', icon: Bell, permission: 'notifications:read' },
      { title: 'Team', to: '/team', icon: UserCog, permission: 'users:manage' },
      { title: 'API keys', to: '/developers/api-keys', icon: KeyRound, permission: 'api_keys:manage' },
      { title: 'Settings', to: '/settings', icon: Settings },
    ],
  },
]

const nav = computed<NavGroup[]>(() =>
  all
    .map((group) => ({
      ...group,
      items: group.items
        .filter((item) => allowed(item.permission, session.can))
        .map((item) => (item.to === '/notifications' ? { ...item, badge: session.unread } : item)),
    }))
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
    :nav="nav"
    :user-name="session.displayName"
    :user-email="session.role"
    :quick-action="session.can('sms:send') || session.can('email:send') ? { label: 'Send message', to: '/send', icon: Send } : undefined"
    :secondary-action="session.can('batches:read') ? { label: 'Messages', to: '/messages', icon: ListChecks } : undefined"
    :support="{ title: 'Need a hand?', text: 'Questions about sending, sender IDs or billing? Contact Stemic support and we\'ll help.' }"
    @sign-out="signOut"
  >
    <template #user-menu>
      <DropdownMenuItem @select="router.push({ name: 'settings' })"><CircleUser aria-hidden="true" /> Account</DropdownMenuItem>
      <DropdownMenuItem v-if="session.can('transactions:read')" @select="router.push({ name: 'statement' })"><CreditCard aria-hidden="true" /> Billing</DropdownMenuItem>
    </template>
    <RouterView />
  </AppShell>
</template>
