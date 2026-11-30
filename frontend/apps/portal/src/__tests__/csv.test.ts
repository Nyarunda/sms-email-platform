import { describe, expect, it } from 'vitest'
import { parseCsv, splitCsvLine } from '../csv'

describe('CSV import', () => {
  it('splits quoted cells', () => {
    expect(splitCsvLine('a,"b, c","say ""hi"""')).toEqual(['a', 'b, c', 'say "hi"'])
  })

  it('maps columns and keeps extra ones as fields', () => {
    const rows = parseCsv('﻿Name,Phone,Email,First Name\r\nJane,+254712345678,,Jane\nNo contact,,,\n')
    expect(rows).toEqual([{ name: 'Jane', phone: '+254712345678', attributes: { first_name: 'Jane' } }])
  })
})
