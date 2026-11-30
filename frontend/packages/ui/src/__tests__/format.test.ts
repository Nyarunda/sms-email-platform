import { describe, expect, it } from 'vitest'
import { formatCents, formatKes, formatNumber, formatRelative, smsSegments } from '../lib/format'

describe('format', () => {
  it('numbers and money', () => {
    expect(formatNumber(1234567)).toBe('1,234,567')
    expect(formatNumber(null)).toBe('—')
    expect(formatKes(1500)).toContain('1,500')
    expect(formatCents(150050)).toContain('1,500.50')
  })

  it('relative times', () => {
    const now = new Date('2026-11-30T12:00:00Z')
    expect(formatRelative('2026-11-30T11:57:00Z', now)).toBe('3 minutes ago')
    expect(formatRelative('2026-12-01T12:00:00Z', now)).toBe('tomorrow')
  })

  it('counts SMS segments like the platform charges', () => {
    expect(smsSegments('')).toMatchObject({ segments: 0 })
    expect(smsSegments('a'.repeat(160))).toMatchObject({ segments: 1, unicode: false })
    expect(smsSegments('a'.repeat(161))).toMatchObject({ segments: 2 })
    expect(smsSegments('Habari 👋')).toMatchObject({ segments: 1, unicode: true })
    expect(smsSegments('€'.repeat(80))).toMatchObject({ segments: 1, length: 160 })
  })
})
