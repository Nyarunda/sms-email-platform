// Shapes of the /admin API responses the console uses.

export type StaffRole = 'owner' | 'sub_admin' | 'account_manager'

export interface StaffMe {
  id: string
  email: string
  name: string
  role: StaffRole
  two_factor_enabled: boolean
  must_change_password: boolean
}

export interface Overview {
  companies: { total: number; active: number }
  messages: Record<string, Record<string, { last_24h: number; last_7d: number }>>
  revenue_kes: { last_24h: number; last_7d: number; last_30d: number }
  credits_sold_30d: { sms: number; email: number }
  mpesa: { succeeded_7d: number; succeeded_kes_7d: number; pending: number; needs_review: number }
  queue: { channel: string; queued: number; sending: number; oldest_due_seconds: number | null }[]
  webhooks: { pending: number; failed_24h: number }
  top_companies_7d: { id: string; name: string; messages: number; credits: number }[]
}

export interface Company {
  id: string
  name: string
  contact_email: string
  sender_id: string | null
  is_active: boolean
  sms_credits: number
  email_credits: number
  created_at: string
}
