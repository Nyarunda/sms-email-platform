import { createApi } from '@stemic/ui'
import { router } from './router'

export const api = createApi({
  tokenKey: 'stemic.console.token',
  onUnauthorized: () => {
    void router.push({ name: 'login', query: { expired: '1' } })
  },
})
