import { createRouter, createWebHistory, type RouteRecordRaw } from 'vue-router'
import { useSession } from './stores/session'

declare module 'vue-router' {
  interface RouteMeta {
    /** Reachable without signing in. */
    public?: boolean
    /** The permission needed (pages are hidden and guarded without it). */
    permission?: string
    title?: string
  }
}

const routes: RouteRecordRaw[] = [
  { path: '/login', name: 'login', component: () => import('./pages/auth/Login.vue'), meta: { public: true, title: 'Sign in' } },
  { path: '/signup', name: 'signup', component: () => import('./pages/auth/Signup.vue'), meta: { public: true, title: 'Create an account' } },
  // The link in the sign-up email: /verify-email?token=...
  { path: '/verify-email', name: 'verify-email', component: () => import('./pages/auth/VerifyEmail.vue'), meta: { public: true, title: 'Confirm your email' } },
  { path: '/change-password', name: 'change-password', component: () => import('./pages/auth/ChangePassword.vue'), meta: { title: 'Choose a new password' } },
  {
    path: '/',
    component: () => import('./layouts/PortalLayout.vue'),
    children: [
      { path: '', name: 'dashboard', component: () => import('./pages/Dashboard.vue'), meta: { title: 'Dashboard' } },
      { path: 'send', name: 'send', component: () => import('./pages/Send.vue'), meta: { title: 'Send', permission: 'sms:send|email:send' } },
      { path: 'messages', name: 'messages', component: () => import('./pages/Messages.vue'), meta: { title: 'Messages', permission: 'batches:read' } },
      { path: 'scheduled', name: 'schedules', component: () => import('./pages/Schedules.vue'), meta: { title: 'Scheduled', permission: 'batches:read' } },
      { path: 'messages/:id', name: 'batch', component: () => import('./pages/Batch.vue'), meta: { title: 'Message details', permission: 'batches:read' } },
      // Old address, kept so links already shared still work.
      { path: 'messages/batches/:id', redirect: (to) => ({ name: 'batch', params: { id: to.params.id } }) },
      { path: 'whatsapp', name: 'whatsapp', component: () => import('./pages/WhatsApp.vue'), meta: { title: 'WhatsApp', permission: 'whatsapp:send' } },
      { path: 'inbox', name: 'inbox', component: () => import('./pages/Inbox.vue'), meta: { title: 'Inbox', permission: 'batches:read' } },
      { path: 'keywords', name: 'keywords', component: () => import('./pages/Keywords.vue'), meta: { title: 'Keywords', permission: 'contacts:manage' } },
      { path: 'flows', name: 'flows', component: () => import('./pages/Flows.vue'), meta: { title: 'USSD and surveys', permission: 'batches:read' } },
      { path: 'flows/:id', name: 'flow', component: () => import('./pages/FlowEditor.vue'), meta: { title: 'Menu or survey', permission: 'batches:read' } },
      { path: 'contacts', name: 'contacts', component: () => import('./pages/Contacts.vue'), meta: { title: 'Contacts', permission: 'contacts:manage' } },
      { path: 'groups', name: 'groups', component: () => import('./pages/Groups.vue'), meta: { title: 'Groups', permission: 'contacts:manage' } },
      { path: 'templates', name: 'templates', component: () => import('./pages/Templates.vue'), meta: { title: 'Templates', permission: 'templates:manage' } },
      { path: 'billing/buy', name: 'buy', component: () => import('./pages/BuyCredits.vue'), meta: { title: 'Buy credits', permission: 'topups:create' } },
      { path: 'billing/statement', name: 'statement', component: () => import('./pages/Statement.vue'), meta: { title: 'Statement', permission: 'transactions:read' } },
      { path: 'usage', name: 'usage', component: () => import('./pages/Usage.vue'), meta: { title: 'Usage', permission: 'stats:read' } },
      { path: 'notifications', name: 'notifications', component: () => import('./pages/Notifications.vue'), meta: { title: 'Notifications', permission: 'notifications:read' } },
      { path: 'team', name: 'team', component: () => import('./pages/Team.vue'), meta: { title: 'Team', permission: 'users:manage' } },
      { path: 'developers/api-keys', name: 'api-keys', component: () => import('./pages/ApiKeys.vue'), meta: { title: 'API keys', permission: 'api_keys:manage' } },
      { path: 'settings', name: 'settings', component: () => import('./pages/Settings.vue'), meta: { title: 'Settings' } },
      { path: ':pathMatch(.*)*', name: 'not-found', component: () => import('./pages/NotFound.vue'), meta: { title: 'Not found' } },
    ],
  },
]

export const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes,
  scrollBehavior: () => ({ top: 0 }),
})

/** "a|b" means either permission is enough. */
export function allowed(permission: string | undefined, can: (p: string) => boolean): boolean {
  return !permission || permission.split('|').some(can)
}

router.beforeEach(async (to) => {
  const session = useSession()
  if (!session.loaded) await session.load()
  if (to.meta.public) {
    // Signed-in people don't need the sign-in page.
    return session.signedIn && to.name === 'login' ? { name: 'dashboard' } : true
  }
  if (!session.signedIn) return { name: 'login', query: to.fullPath !== '/' ? { next: to.fullPath } : {} }
  if (session.mustChangePassword && to.name !== 'change-password') return { name: 'change-password' }
  if (!allowed(to.meta.permission, session.can)) return { name: 'dashboard' }
  return true
})

router.afterEach((to) => {
  document.title = to.meta.title ? `${to.meta.title} · Stemic` : 'Stemic'
})
