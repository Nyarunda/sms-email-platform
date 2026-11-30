import { describe, expect, it, vi } from 'vitest'
import { ApiError, createApi, queryString } from '../lib/api'

function memoryStorage() {
  const data = new Map<string, string>()
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    removeItem: (k: string) => void data.delete(k),
  }
}

function respond(status: number, body: unknown) {
  return new Response(body === undefined ? '' : JSON.stringify(body), { status })
}

describe('queryString', () => {
  it('drops empty values', () => {
    expect(queryString({ a: 1, b: undefined, c: '', d: null, e: 'x y' })).toBe('?a=1&e=x+y')
    expect(queryString({})).toBe('')
  })
})

describe('createApi', () => {
  it('sends the token and JSON, and parses the reply', async () => {
    const fetch = vi.fn(async () => respond(200, { ok: true }))
    const storage = memoryStorage()
    const api = createApi({ tokenKey: 't', fetch, storage })
    api.token = 'secret'
    const result = await api.post<{ ok: boolean }>('/v1/things', { name: 'x' })
    expect(result).toEqual({ ok: true })
    const [url, init] = fetch.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/v1/things')
    const headers = new Headers(init.headers)
    expect(headers.get('Authorization')).toBe('Bearer secret')
    expect(headers.get('Content-Type')).toBe('application/json')
    expect(init.body).toBe('{"name":"x"}')
  })

  it('turns API errors into ApiError with the server message', async () => {
    const api = createApi({ tokenKey: 't', fetch: async () => respond(402, { error: 'not enough SMS credits' }), storage: memoryStorage() })
    await expect(api.get('/v1/x')).rejects.toMatchObject({ status: 402, message: 'not enough SMS credits' })
    await expect(api.get('/v1/x')).rejects.toBeInstanceOf(ApiError)
  })

  it('signs out on 401 when a session existed', async () => {
    const storage = memoryStorage()
    const onUnauthorized = vi.fn()
    const api = createApi({ tokenKey: 't', fetch: async () => respond(401, { error: 'expired' }), storage, onUnauthorized })
    api.token = 'old'
    await expect(api.get('/v1/account')).rejects.toBeInstanceOf(ApiError)
    expect(api.token).toBeNull()
    expect(onUnauthorized).toHaveBeenCalledOnce()
  })

  it('does not treat a failed login as an expired session', async () => {
    const onUnauthorized = vi.fn()
    const api = createApi({ tokenKey: 't', fetch: async () => respond(401, { error: 'wrong password' }), storage: memoryStorage(), onUnauthorized })
    api.token = 'x'
    await expect(api.post('/v1/auth/login', {})).rejects.toBeInstanceOf(ApiError)
    expect(onUnauthorized).not.toHaveBeenCalled()
  })
})
