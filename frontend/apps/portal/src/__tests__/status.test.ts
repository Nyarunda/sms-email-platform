import { describe, expect, it } from 'vitest'
import { statusVariant } from '../status'

describe('statusVariant', () => {
  it('colours statuses', () => {
    expect(statusVariant('delivered')).toBe('success')
    expect(statusVariant('failed')).toBe('destructive')
    expect(statusVariant('queued')).toBe('warning')
    expect(statusVariant('something-new')).toBe('secondary')
  })
})
