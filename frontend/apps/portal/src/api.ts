import { createApi } from '@stemic/ui'
import { router } from './router'

/** The one API client for the portal; a lapsed session goes back to sign-in. */
export const api = createApi({
  tokenKey: 'stemic.portal.token',
  onUnauthorized: () => {
    void router.push({ name: 'login', query: { expired: '1' } })
  },
})
