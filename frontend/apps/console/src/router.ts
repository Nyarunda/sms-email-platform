import { createRouter, createWebHistory } from 'vue-router'
import { useStaffSession } from './stores/session'

declare module 'vue-router' {
  interface RouteMeta {
    public?: boolean
    title?: string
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
        { path: ':pathMatch(.*)*', redirect: '/' },
      ],
    },
  ],
})

router.beforeEach(async (to) => {
  const session = useStaffSession()
  if (!session.loaded) await session.load()
  if (to.meta.public) return session.signedIn && to.name === 'login' ? { name: 'overview' } : true
  return session.signedIn ? true : { name: 'login' }
})

router.afterEach((to) => {
  document.title = to.meta.title ? `${to.meta.title} · Stemic Console` : 'Stemic Console'
})
