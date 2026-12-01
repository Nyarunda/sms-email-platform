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
  account_number: string
  whatsapp_credits: number
  billing_mode: string
}

export interface Usage {
  channel: string
  messages: number
  failed: number
}

export interface Transaction {
  id: number
  channel: string
  /** topup | debit | refund | adjustment | bonus */
  kind: string
  amount: number
  balance_after: number
  reference: string | null
  amount_paid_cents: number | null
  created_at: string
}

/** GET /admin/clients/{id}: one company's page. */
export interface CompanyDetail extends Company {
  billing_mode: 'prepaid' | 'postpaid'
  send_rate_per_second: number | null
  sms_credit_limit: number
  email_credit_limit: number
  payment_terms_days: number
  sms_price_cents: number | null
  email_price_cents: number | null
  approval_threshold: number | null
  usage_30d: Usage[]
  paid_30d_cents: number
  recent_transactions: Transaction[]
}

export interface CompanyUser {
  id: string
  email: string
  name: string
  role: string
  is_active: boolean
  created_at: string
}

/** An M-Pesa payment that needs a person (GET /admin/payments/review). */
export interface PaymentReview {
  id: string
  client_id: string
  channel: string
  credits: number
  amount_kes: number
  phone: string
  checkout_request_id: string | null
  result_code: string | null
  result_desc: string | null
  created_at: string
  review_proposed_by: string | null
  review_proposed_receipt: string | null
  review_proposed_note: string | null
  review_proposed_at: string | null
}

export interface SenderNetwork {
  network: string
  status: string
  reference: string | null
  decided_at: string | null
  expires_at: string | null
}

export interface SenderDocument {
  id: string
  kind: string
  filename: string
  content_type: string
  size_bytes: number
  uploaded_at: string
}

export interface SenderIdApplication {
  id: string
  client_id: string
  name: string
  purpose: string
  status: string
  sample_message: string | null
  staff_note: string | null
  submitted_at: string | null
  created_at: string
  networks: SenderNetwork[]
  documents: SenderDocument[]
}

/** A Paybill payment nobody could match to a company. */
export interface PaybillPayment {
  id: string
  trans_id: string
  trans_time: string | null
  amount_kes: number
  bill_ref: string
  msisdn: string | null
  payer_name: string | null
  status: string
  client_id: string | null
  proposed_by: string | null
  proposed_client_id: string | null
  proposed_channel: string | null
  proposed_note: string | null
  received_at: string
}

export interface CardPayment {
  id: string
  client_id: string
  channel: string
  credits: number
  amount_kes: number
  status: string
  result_desc: string | null
  created_at: string
}

export interface PriceTier {
  min_credits: number
  price_cents: number
}

/** GET /admin/pricing: per channel, the default price and volume tiers. */
export type PriceList = Record<string, { default_price_cents: number; tiers: PriceTier[] }>

export interface ProviderHealth {
  /** active | paused | misconfigured | disabled */
  state: string
  consecutive_failures: number
  paused_for_seconds: number | null
  last_error: string | null
  problem: string | null
}

export interface ProviderAccount {
  id: string
  name: string
  /** sms | email | whatsapp | payments */
  channel: string
  kind: string
  settings: Record<string, string>
  /** Names of the secret fields that are set (values are never shown). */
  secret_fields: string[]
  priority: number
  is_enabled: boolean
  /** Position in the sending order; null when not used. */
  sending_order: number | null
  health: ProviderHealth
  created_at: string
  updated_at: string
}

export interface ProviderList {
  accounts: ProviderAccount[]
  fallback: Record<string, { provider: string; in_use: boolean }>
}

export interface StaffMember {
  id: string
  email: string
  name: string
  role: StaffRole
  is_active: boolean
  created_at: string
  two_factor_enabled: boolean
  client_ids: string[]
}

export interface AuditEntry {
  id: number
  /** staff | client_user | api_key | system */
  actor_type: string
  actor_id: string | null
  actor_name: string | null
  client_id: string | null
  client_name: string | null
  action: string
  details: Record<string, unknown>
  created_at: string
}

export interface InboundNumber {
  number: string
  /** shortcode | longcode */
  kind: string
  /** null: shared by every company (keywords decide who gets replies). */
  client_id: string | null
}

export interface UssdCode {
  code: string
  client_id: string | null
  flow_id: string | null
}

export interface PremiumService {
  id: string
  client_id: string
  name: string
  number: string
  keyword: string
  /** on_demand | subscription */
  kind: string
  price_cents: number
  /** The company's share in basis points (5000 = 50%). */
  company_share_bp: number
  is_active: boolean
  active_subscribers: number
  created_at: string
}

export interface PremiumRevenue {
  from: string
  to: string
  gross_cents: number
  company_share_cents: number
  services: {
    service_id: string
    client_id: string
    name: string
    keyword: string
    sent: number
    delivered: number
    gross_cents: number
    company_share_cents: number
  }[]
}

export interface Invoice {
  id: string
  number: string
  client_id: string
  period_start: string
  period_end: string
  sms_credits: number
  sms_price_cents: number
  email_credits: number
  email_price_cents: number
  amount_kes: number
  /** issued | paid | void */
  status: string
  issued_at: string
  due_at: string
  paid_at: string | null
  payment_reference: string | null
  overdue: boolean
}

export interface Suppression {
  channel: string
  recipient: string
  reason: string
  detail: string | null
  created_at: string
}

export interface FoundMessage {
  id: number
  batch_id: string | null
  client_id: string
  client_name: string
  channel: string
  recipient: string
  status: string
  delivery_status: string | null
  delivery_detail: string | null
  last_error: string | null
  credits: number
  created_at: string
  sent_at: string | null
}
