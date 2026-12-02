// Shapes of the /v1 API responses the portal uses (see backend/src/routes).

export type Channel = 'sms' | 'email' | 'whatsapp'

export interface Me {
  client_id: string
  client_name: string
  actor: { type: 'user'; id: string; role: string } | { type: 'api_key'; id: string }
  permissions: string[]
}

export interface Account {
  id: string
  name: string
  contact_email: string
  sender_id: string | null
  account_number: string
  billing_mode: 'prepaid' | 'postpaid'
  sms_credit_limit: number
  email_credit_limit: number
  sms_credits: number
  email_credits: number
  whatsapp_credits: number
  sms_warning_at: number
  sms_critical_at: number
  email_warning_at: number
  email_critical_at: number
  created_at: string
}

export interface ChannelStats {
  messages: number
  queued: number
  sent: number
  failed: number
  unknown: number
  cancelled: number
  delivered: number
  undelivered: number
  complained: number
  delivery_rate_percent: number | null
  success_rate_percent: number | null
  credits_spent: number
  credits_bought: number
  amount_paid_kes: number
  balance: number
}

export interface StatsSummary {
  days: number
  channels: Record<Channel, ChannelStats>
}

export interface DailyPoint {
  day: string
  messages: number
  sent: number
  failed: number
  delivered: number
  undelivered: number
  credits_spent: number
}

export interface DailyStats {
  days: number
  time_zone: string
  series: DailyPoint[]
}

export interface Message {
  id: number
  batch_id: string
  channel: Channel
  recipient: string
  status: string
  delivery_status: string | null
  credits: number
  attempts: number
  last_error: string | null
  delivery_detail: string | null
  created_at: string
  sent_at: string | null
  delivered_at: string | null
  /** The text this person got (in the list only, not the CSV export). */
  text?: string
}

export interface MessagePage {
  messages: Message[]
  next_before_id: number | null
}

export interface BatchStatus {
  batch_id: string
  channel: Channel
  created_at: string
  /** Sender ID or email address chosen; null means the platform default. */
  from: string | null
  subject: string | null
  /** The shared text; for personalised sends, with the fields left blank. */
  body: string
  /** People got different texts: each one's is on its message (`text`). */
  personalised: boolean
  total: number
  credits_charged: number
  approval_status: string
  review_note: string | null
  queued: number
  sending: number
  sent: number
  failed: number
  unknown: number
  cancelled: number
  finished: boolean
  delivered: number
  undelivered: number
  complained: number
  failures: { recipient: string; error: string | null }[]
}

export interface SendResult {
  batch_id?: string
  status?: string
  messages?: number
  credits_charged?: number
  schedule_id?: string
}

export interface Contact {
  id: string
  name: string
  phone: string | null
  email: string | null
  attributes: Record<string, string>
  opted_out: boolean
  created_at: string
  updated_at: string
}

export interface ContactPage {
  total: number
  contacts: Contact[]
}

export interface Group {
  id: string
  name: string
  description: string
  members: number
  created_at: string
}

export interface Template {
  id: string
  name: string
  channel: Channel
  subject: string | null
  body: string
  body_html: string | null
  created_at: string
  updated_at: string
}

export interface ApiKey {
  id: string
  name: string
  key_prefix: string
  scopes: string[]
  created_at: string
  revoked_at: string | null
}

export interface TeamMember {
  id: string
  email: string
  name: string
  role: string
  is_active: boolean
  created_at: string
}

export interface Transaction {
  id: number
  channel: Channel
  kind: string
  amount: number
  balance_after: number
  reference: string | null
  amount_paid_cents: number | null
  created_at: string
}

export interface Notification {
  id: number
  kind: string
  message: string
  created_at: string
}

export interface MpesaPayment {
  id: string
  channel: Channel
  credits: number
  amount_kes: number
  phone: string
  status: string
  result_desc: string | null
  receipt_number: string | null
  created_at: string
  completed_at: string | null
}

export interface PaybillDetails {
  paybill: string
  account_numbers: { sms: string; email: string }
  how_to_pay: string
}

export interface PriceQuote {
  channel: Channel
  credits: number
  price_cents_per_credit: number
  /** negotiated | tier | default */
  basis: string
  amount_kes: number
  /** Smallest and largest single top-up, in KES. */
  min_topup_kes?: number
  max_topup_kes?: number
}

export interface Schedule {
  id: string
  name: string
  channel: Channel
  /** none | daily | weekly */
  repeat: string
  /** active | paused | completed | cancelled */
  status: string
  next_run_at: string
  run_count: number
  last_run_at: string | null
  last_batch_id: string | null
  last_error: string | null
  created_at: string
}

/** An SMS or WhatsApp message someone sent in. */
export interface InboundMessage {
  id: number
  /** The number they texted. */
  number: string
  from_number: string
  text: string
  keyword: string | null
  /** received | subscribed | opted_out | unmatched */
  action: string
  received_at: string
  channel: 'sms' | 'whatsapp'
  premium: boolean
}

export interface InboundNumberOption {
  number: string
  /** shortcode | longcode */
  kind: string
  /** Yours alone (true), or shared with keywords (false). */
  dedicated: boolean
}

export interface Keyword {
  id: string
  number: string
  keyword: string
  auto_reply: string | null
  subscribe_group_id: string | null
  is_active: boolean
  messages: number
  created_at: string
}

export interface WhatsappTemplate {
  id: string
  name: string
  language: string
  /** marketing | utility | authentication */
  category: string
  body: string
  param_count: number
  /** pending | approved | rejected | paused | disabled */
  status: string
  rejection_reason: string | null
  created_at: string
}

// ---- USSD menus and SMS surveys ----

export type InputKind = 'text' | 'number' | 'phone' | 'rating'

export type Condition =
  | { op: 'eq' | 'contains'; value: string }
  | { op: 'in'; values: string[] }
  | { op: 'lt' | 'gt'; value: number }
  | { op: 'between'; min: number; max: number }

export interface Branch {
  when: Condition
  /** Test this earlier answer instead of the one just given. */
  var?: string
  next: string
}

export interface MenuOption {
  label: string
  next: string
  value?: string
}

export type FlowNode =
  | { type: 'menu'; text: string; options: MenuOption[]; save_as?: string }
  | { type: 'input'; text: string; save_as: string; kind?: InputKind; next: string; branches?: Branch[] }
  | { type: 'end'; text: string }

export interface FlowDefinition {
  start: string
  nodes: Record<string, FlowNode>
}

export interface FlowSummary {
  id: string
  name: string
  /** ussd | survey */
  kind: string
  /** draft | live | closed */
  status: string
  sessions: number
  completed: number
  updated_at: string
}

export interface Flow {
  id: string
  name: string
  kind: string
  status: string
  definition: FlowDefinition
  created_at: string
  updated_at: string
}

export interface FlowSession {
  id: number
  /** ussd | sms */
  channel: string
  phone: string
  /** active | completed | abandoned */
  status: string
  answers: Record<string, string>
  steps: number
  started_at: string
  completed_at: string | null
}

export interface FlowResults {
  sessions: number
  active: number
  completed: number
  abandoned: number
  answers: Record<string, { distinct_values: number; top: { value: string; count: number }[] }>
}

export interface UssdCodeView {
  code: string
  flow_id: string | null
  flow_name: string | null
}

export interface SimulatorScreen {
  text: string
  end: boolean
  ussd: string
  session: { node: string; answers: Record<string, string>; steps: number }
}

export interface Notification {
  id: number
  /** low_balance_warning | low_balance_critical | payment | invoice | sender_id | approval_needed | schedule_problem | security */
  kind: string
  message: string
  created_at: string
  read_at: string | null
}
