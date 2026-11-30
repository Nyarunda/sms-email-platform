/** A contact row for POST /v1/contacts/import. */
export interface ImportRow {
  name?: string
  phone?: string
  email?: string
  attributes?: Record<string, string>
}

/** Splits one CSV line, honouring "quoted, values" and "" escapes. */
export function splitCsvLine(line: string): string[] {
  const cells: string[] = []
  let cell = ''
  let quoted = false
  for (let i = 0; i < line.length; i++) {
    const c = line[i]
    if (quoted) {
      if (c === '"' && line[i + 1] === '"') {
        cell += '"'
        i++
      } else if (c === '"') {
        quoted = false
      } else {
        cell += c
      }
    } else if (c === '"') {
      quoted = true
    } else if (c === ',') {
      cells.push(cell.trim())
      cell = ''
    } else {
      cell += c
    }
  }
  cells.push(cell.trim())
  return cells
}

/** "name,phone,email,..." with a header row into import rows (extra columns become attributes). */
export function parseCsv(text: string): ImportRow[] {
  const lines = text.replace(/^﻿/, '').split(/\r?\n/).filter((l) => l.trim())
  const header = lines.shift()
  if (!header) return []
  const keys = splitCsvLine(header).map((k) => k.toLowerCase().replace(/\s+/g, '_'))
  return lines
    .map((line) => {
      const cells = splitCsvLine(line)
      const row: ImportRow = {}
      const attributes: Record<string, string> = {}
      keys.forEach((key, i) => {
        const value = cells[i]
        if (!value) return
        if (key === 'name' || key === 'phone' || key === 'email') row[key] = value
        else attributes[key] = value
      })
      if (Object.keys(attributes).length) row.attributes = attributes
      return row
    })
    .filter((row) => row.phone || row.email)
}
