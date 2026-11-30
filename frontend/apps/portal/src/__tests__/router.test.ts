import { describe, expect, it } from 'vitest'
import { allowed } from '../router'

describe('allowed', () => {
  const can = (p: string) => ['sms:send', 'batches:read'].includes(p)
  it('needs one of the listed permissions', () => {
    expect(allowed(undefined, can)).toBe(true)
    expect(allowed('batches:read', can)).toBe(true)
    expect(allowed('sms:send|email:send', can)).toBe(true)
    expect(allowed('users:manage', can)).toBe(false)
  })
})
