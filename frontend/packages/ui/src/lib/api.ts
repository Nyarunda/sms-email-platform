// A small typed client for the Stemic API. The session token is kept in
// sessionStorage, so it disappears when the browser tab closes.

export class ApiError extends Error {
  readonly status: number
  readonly body: unknown

  constructor(status: number, message: string, body: unknown) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.body = body
  }
}

export type Query = Record<string, string | number | boolean | null | undefined>

/** `{ a: 1, b: undefined }` -> "?a=1". */
export function queryString(params: Query = {}): string {
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') search.set(key, String(value))
  }
  const text = search.toString()
  return text ? `?${text}` : ''
}

export interface ApiOptions {
  /** sessionStorage key for the token. */
  tokenKey: string
  /** Prefix for every path (empty = same origin). */
  baseUrl?: string
  /** Called when a signed-in request comes back 401 (session over). */
  onUnauthorized?: () => void
  /** For tests. */
  fetch?: typeof fetch
  storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>
}

export interface ApiClient {
  token: string | null
  request<T>(method: string, path: string, body?: unknown, headers?: Record<string, string>): Promise<T>
  get<T>(path: string, query?: Query): Promise<T>
  post<T>(path: string, body?: unknown, headers?: Record<string, string>): Promise<T>
  put<T>(path: string, body?: unknown): Promise<T>
  patch<T>(path: string, body?: unknown): Promise<T>
  del<T>(path: string): Promise<T>
  /** Sends a file as the raw request body (e.g. a PDF). */
  upload<T>(path: string, file: Blob, headers?: Record<string, string>): Promise<T>
  /** Downloads a file (e.g. a CSV export) with the session token. */
  download(path: string, filename: string): Promise<void>
}

export function createApi(options: ApiOptions): ApiClient {
  const doFetch = options.fetch ?? ((...args: Parameters<typeof fetch>) => fetch(...args))
  const storage = options.storage ?? sessionStorage
  const base = options.baseUrl ?? ''

  async function send(method: string, path: string, init: RequestInit): Promise<Response> {
    const headers = new Headers(init.headers)
    headers.set('Accept', 'application/json')
    const token = storage.getItem(options.tokenKey)
    if (token) headers.set('Authorization', `Bearer ${token}`)
    const response = await doFetch(`${base}${path}`, {
      ...init,
      method,
      headers,
      credentials: 'same-origin',
      cache: 'no-store',
    })
    if (!response.ok) {
      const text = await response.text()
      let body: unknown = text
      try {
        body = text ? JSON.parse(text) : null
      } catch {
        // not JSON
      }
      const serverMessage =
        body && typeof body === 'object' && 'error' in body ? (body as { error: unknown }).error : undefined
      const message =
        typeof serverMessage === 'string' && serverMessage
          ? serverMessage
          : `${response.status} ${response.statusText}`.trim()
      if (response.status === 401 && token && !path.includes('/auth/')) {
        storage.removeItem(options.tokenKey)
        options.onUnauthorized?.()
      }
      throw new ApiError(response.status, message, body)
    }
    return response
  }

  async function json<T>(response: Response): Promise<T> {
    const text = await response.text()
    return (text ? JSON.parse(text) : null) as T
  }

  const client: ApiClient = {
    get token() {
      return storage.getItem(options.tokenKey)
    },
    set token(value: string | null) {
      if (value) storage.setItem(options.tokenKey, value)
      else storage.removeItem(options.tokenKey)
    },
    async request<T>(method: string, path: string, body?: unknown, headers: Record<string, string> = {}) {
      const init: RequestInit = { headers: { ...headers } }
      if (body !== undefined) {
        init.headers = { ...headers, 'Content-Type': 'application/json' }
        init.body = JSON.stringify(body)
      }
      return json<T>(await send(method, path, init))
    },
    get: <T>(path: string, query?: Query) => client.request<T>('GET', `${path}${queryString(query)}`),
    post: <T>(path: string, body: unknown = {}, headers?: Record<string, string>) =>
      client.request<T>('POST', path, body, headers),
    put: <T>(path: string, body: unknown = {}) => client.request<T>('PUT', path, body),
    patch: <T>(path: string, body: unknown = {}) => client.request<T>('PATCH', path, body),
    del: <T>(path: string) => client.request<T>('DELETE', path),
    async upload<T>(path: string, file: Blob, headers: Record<string, string> = {}) {
      const response = await send('POST', path, {
        headers: { 'Content-Type': file.type || 'application/octet-stream', ...headers },
        body: file,
      })
      return json<T>(response)
    },
    async download(path: string, filename: string) {
      const response = await send('GET', path, {})
      const url = URL.createObjectURL(await response.blob())
      const link = document.createElement('a')
      link.href = url
      link.download = filename
      link.click()
      setTimeout(() => URL.revokeObjectURL(url), 1000)
    },
  }
  return client
}
