<script setup lang="ts">
import { Alert, Badge, Button, Card, CardContent, EmptyState, formatDate, PageHeader, Skeleton } from '@stemic/ui'
import { AlertTriangle, BadgeCheck, Bell, CalendarX, CheckCheck, CreditCard, FileText, ShieldAlert, Wallet } from 'lucide-vue-next'
import { computed, onMounted, ref, type Component } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api'
import { run, useResource } from '../composables/useResource'
import { useSession } from '../stores/session'
import type { Notification } from '../types'

/** Everything the platform told you about your account, newest first. */
const router = useRouter()
const session = useSession()
const PAGE = 50
const onlyUnread = ref(false)
const list = useResource(() => api.get<Notification[]>('/v1/account/notifications', { limit: PAGE, unread: onlyUnread.value || undefined }), [] as Notification[])
const older = ref<Notification[]>([])
const rows = computed(() => [...list.data.value, ...older.value])
const more = computed(() => (older.value.length ? older.value.length % PAGE === 0 : list.data.value.length === PAGE))
function show(unread: boolean) {
  onlyUnread.value = unread
  older.value = []
  void list.reload()
}
async function loadMore() {
  const last = rows.value[rows.value.length - 1]
  if (!last) return
  const page = await run(() => api.get<Notification[]>('/v1/account/notifications', { limit: PAGE, unread: onlyUnread.value || undefined, before_id: last.id }))
  if (page) older.value = [...older.value, ...page]
}

/** What each kind looks like and where "View" goes. */
interface Kind {
  label: string
  icon: Component
  tone: string
  action?: { label: string; to: string }
}
const KINDS: Record<string, Kind> = {
  low_balance_warning: { label: 'Credits running low', icon: Wallet, tone: 'text-warning', action: { label: 'Buy credits', to: '/billing/buy' } },
  low_balance_critical: { label: 'Credits almost gone', icon: AlertTriangle, tone: 'text-destructive', action: { label: 'Buy credits', to: '/billing/buy' } },
  payment: { label: 'Payment', icon: CreditCard, tone: 'text-success', action: { label: 'View statement', to: '/billing/statement' } },
  invoice: { label: 'Invoice', icon: FileText, tone: 'text-foreground', action: { label: 'View statement', to: '/billing/statement' } },
  sender_id: { label: 'Sender ID', icon: BadgeCheck, tone: 'text-foreground', action: { label: 'View settings', to: '/settings' } },
  approval_needed: { label: 'Waiting for approval', icon: Bell, tone: 'text-warning', action: { label: 'View messages', to: '/messages' } },
  schedule_problem: { label: 'Scheduled message problem', icon: CalendarX, tone: 'text-destructive', action: { label: 'View scheduled', to: '/scheduled' } },
  security: { label: 'Security', icon: ShieldAlert, tone: 'text-warning', action: { label: 'Review API keys', to: '/developers/api-keys' } },
}
const kindOf = (k: string): Kind => KINDS[k] ?? { label: 'Notice', icon: Bell, tone: 'text-foreground' }

/** Today / Yesterday / the date, for grouping. */
function dayLabel(iso: string) {
  const d = new Date(iso)
  const today = new Date()
  const yesterday = new Date(Date.now() - 86_400_000)
  if (d.toDateString() === today.toDateString()) return 'Today'
  if (d.toDateString() === yesterday.toDateString()) return 'Yesterday'
  return d.toLocaleDateString('en-KE', { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' })
}
const groups = computed(() => {
  const out: { day: string; items: Notification[] }[] = []
  for (const n of rows.value) {
    const day = dayLabel(n.created_at)
    const last = out[out.length - 1]
    if (last?.day === day) last.items.push(n)
    else out.push({ day, items: [n] })
  }
  return out
})
const time = (iso: string) => new Date(iso).toLocaleTimeString('en-KE', { hour: 'numeric', minute: '2-digit' })

async function markRead(ids?: number[]) {
  const done = await run(() => api.post<{ marked: number }>('/v1/account/notifications/read', ids ? { ids } : {}), ids ? undefined : 'All marked as read')
  if (!done) return
  // The lists are replaced, not changed in place, so the page redraws.
  const now = new Date().toISOString()
  const mark = (n: Notification) => (!ids || ids.includes(n.id) ? { ...n, read_at: n.read_at ?? now } : n)
  list.data.value = list.data.value.map(mark)
  older.value = older.value.map(mark)
  if (onlyUnread.value) show(true)
  void session.refreshUnread()
}
async function open(n: Notification) {
  if (!n.read_at) void markRead([n.id])
  const to = kindOf(n.kind).action?.to
  if (to) await router.push(to)
}
onMounted(() => void session.refreshUnread())
</script>

<template>
  <PageHeader title="Notifications" description="Payments, low credits, approvals, invoices and security notices for your account.">
    <template #actions>
      <div class="bg-muted flex rounded-lg p-0.5 text-sm">
        <button type="button" class="rounded-md px-3 py-1" :class="!onlyUnread ? 'bg-background shadow-xs' : 'text-muted-foreground'" @click="show(false)">All</button>
        <button type="button" class="rounded-md px-3 py-1" :class="onlyUnread ? 'bg-background shadow-xs' : 'text-muted-foreground'" @click="show(true)">
          Unread<Badge v-if="session.unread" class="ml-1.5">{{ session.unread }}</Badge>
        </button>
      </div>
      <Button size="sm" variant="outline" :disabled="!session.unread" @click="markRead()"><CheckCheck /> Mark all as read</Button>
    </template>
  </PageHeader>

  <Alert v-if="list.error.value" variant="destructive">{{ list.error.value }}</Alert>
  <div v-else-if="list.loading.value && !rows.length" class="grid gap-3"><Skeleton v-for="i in 4" :key="i" class="h-20 rounded-xl" /></div>
  <EmptyState v-else-if="!rows.length" :title="onlyUnread ? 'You are all caught up' : 'No notifications yet'" description="We'll tell you here when a payment arrives, credits run low or something needs your attention." />
  <div v-else class="grid gap-6">
    <section v-for="g in groups" :key="g.day" class="grid gap-2">
      <h2 class="text-muted-foreground text-sm font-medium">{{ g.day }}</h2>
      <Card v-for="n in g.items" :key="n.id" :class="!n.read_at ? 'border-primary/30' : ''">
        <CardContent class="flex items-start gap-3 py-4">
          <component :is="kindOf(n.kind).icon" class="mt-0.5 size-5 shrink-0" :class="kindOf(n.kind).tone" aria-hidden="true" />
          <div class="grid min-w-0 flex-1 gap-1">
            <p class="flex flex-wrap items-center gap-2 text-sm font-medium">
              {{ kindOf(n.kind).label }}
              <span v-if="!n.read_at" class="bg-primary size-2 rounded-full" aria-label="unread" />
              <span class="text-muted-foreground ml-auto text-xs font-normal" :title="formatDate(n.created_at)">{{ time(n.created_at) }}</span>
            </p>
            <p class="text-muted-foreground text-sm">{{ n.message }}</p>
            <div class="mt-1 flex gap-2">
              <Button v-if="kindOf(n.kind).action" size="sm" variant="outline" @click="open(n)">{{ kindOf(n.kind).action!.label }}</Button>
              <Button v-if="!n.read_at" size="sm" variant="ghost" @click="markRead([n.id])">Mark as read</Button>
            </div>
          </div>
        </CardContent>
      </Card>
    </section>
    <div v-if="more" class="flex justify-center"><Button variant="outline" size="sm" @click="loadMore">Show older</Button></div>
  </div>
</template>
