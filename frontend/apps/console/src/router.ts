import { createRouter, createWebHistory } from 'vue-router'
import { useStaffSession } from './stores/session'

declare module 'vue-router' {
  interface RouteMeta {
    public?: boolean
    title?: string
    /** Owners and sub-admins only. */
    senior?: boolean
  }
}

export const router = createRouter({
  history: createWebHistory(import.meta.env.BASE_URL),
  routes: [
    { path: '/login', name: 'login', component: () => import('./pages/Login.vue'), meta: { public: true, title: 'Sign in' } },
    {
      path: '/',
      component: () => import('./layouts/ConsoleLayout.vue'),
      children: [
        { path: '', name: 'overview', component: () => import('./pages/Overview.vue'), meta: { title: 'Overview' } },
        { path: 'companies', name: 'companies', component: () => import('./pages/Companies.vue'), meta: { title: 'Companies' } },
        { path: 'companies/:id', name: 'company', component: () => import('./pages/Company.vue'), meta: { title: 'Company' } },
        { path: 'reviews', name: 'reviews', component: () => import('./pages/Reviews.vue'), meta: { title: 'Reviews' } },
        { path: 'find', name: 'support', component: () => import('./pages/Support.vue'), meta: { title: 'Find messages' } },
        { path: 'invoices', name: 'invoices', component: () => import('./pages/Invoices.vue'), meta: { title: 'Invoices' } },
        { path: 'numbers', name: 'numbers', component: () => import('./pages/Numbers.vue'), meta: { title: 'Numbers and codes' } },
        { path: 'premium', name: 'premium', component: () => import('./pages/Premium.vue'), meta: { title: 'Premium SMS', senior: true } },
        { path: 'pricing', name: 'pricing', component: () => import('./pages/Pricing.vue'), meta: { title: 'Pricing' } },
        { path: 'providers', name: 'providers', component: () => import('./pages/Providers.vue'), meta: { title: 'Providers' } },
        { path: 'staff', name: 'staff', component: () => import('./pages/Staff.vue'), meta: { title: 'Staff', senior: true } },
        { path: 'audit-log', name: 'audit', component: () => import('./pages/AuditLog.vue'), meta: { title: 'Audit log', senior: true } },
        { path: 'account', name: 'account', component: () => import('./pages/Account.vue'), meta: { title: 'Your account' } },
        { path: ':pathMatch(.*)*', redirect: '/' },
      ],
    },
  ],
})

router.beforeEach(async (to) => {
  const session = useStaffSession()
  if (!session.loaded) await session.load()
  if (to.meta.public) return session.signedIn && to.name === 'login' ? { name: 'overview' } : true
  if (!session.signedIn) return { name: 'login', query: to.fullPath !== '/' ? { next: to.fullPath } : {} }
  // A temporary password must be replaced before anything else works.
  if (session.me?.must_change_password && to.name !== 'account') return { name: 'account' }
  if (to.meta.senior && !session.isSenior) return { name: 'overview' }
  return true
})

router.afterEach((to) => {
  document.title = to.meta.title ? `${to.meta.title} · Stemic Console` : 'Stemic Console'
})
