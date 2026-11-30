// Formatting for numbers, money and dates, in Kenyan English by default.

const LOCALE = 'en-KE'

export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) return '—'
  return new Intl.NumberFormat(LOCALE).format(value)
}

/** Whole shillings: 1500 -> "KES 1,500". */
export function formatKes(value: number | null | undefined): string {
  if (value === null || value === undefined) return '—'
  return new Intl.NumberFormat(LOCALE, { style: 'currency', currency: 'KES', maximumFractionDigits: 0 }).format(value)
}

/** Cents: 150050 -> "KES 1,500.50". */
export function formatCents(value: number | null | undefined): string {
  if (value === null || value === undefined) return '—'
  return new Intl.NumberFormat(LOCALE, { style: 'currency', currency: 'KES', minimumFractionDigits: 2 }).format(value / 100)
}

export function formatPercent(value: number | null | undefined, digits = 1): string {
  if (value === null || value === undefined) return '—'
  return `${value.toFixed(digits)}%`
}

export function formatDate(value: string | null | undefined): string {
  if (!value) return '—'
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return new Intl.DateTimeFormat(LOCALE, { dateStyle: 'medium', timeStyle: 'short' }).format(date)
}

/** "3 minutes ago", "in 2 hours". */
export function formatRelative(value: string | null | undefined, now: Date = new Date()): string {
  if (!value) return '—'
  const date = new Date(value)
  const seconds = Math.round((date.getTime() - now.getTime()) / 1000)
  const units: [Intl.RelativeTimeFormatUnit, number][] = [
    ['year', 31_536_000],
    ['month', 2_592_000],
    ['week', 604_800],
    ['day', 86_400],
    ['hour', 3_600],
    ['minute', 60],
  ]
  const rtf = new Intl.RelativeTimeFormat(LOCALE, { numeric: 'auto' })
  for (const [unit, size] of units) {
    if (Math.abs(seconds) >= size) return rtf.format(Math.round(seconds / size), unit)
  }
  return rtf.format(seconds, 'second')
}

/** SMS segments the way the platform charges them: 160 GSM / 70 Unicode, 153 / 67 when split. */
export function smsSegments(text: string): { segments: number; unicode: boolean; length: number } {
  const gsm = /^[@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ ÆæßÉ !"#¤%&'()*+,\-./0-9:;<=>?¡A-ZÄÖÑÜ§¿a-zäöñüà^{}\\[~\]|€]*$/
  const unicode = !gsm.test(text)
  const length = unicode ? [...text].length : [...text].reduce((n, c) => n + ('^{}\\[~]|€'.includes(c) ? 2 : 1), 0)
  if (length === 0) return { segments: 0, unicode, length }
  const single = unicode ? 70 : 160
  const multi = unicode ? 67 : 153
  return { segments: length <= single ? 1 : Math.ceil(length / multi), unicode, length }
}
