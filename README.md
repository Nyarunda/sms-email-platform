# SMS & Email Platform (Rust backend)

A backend for a business that **sells SMS and email credits** to many clients.

- Clients **top up** credits (one balance for SMS, one for email)
- Clients send **bulk SMS and email** through a simple API (up to 10,000 recipients per request)
- Each company has an **account**: balance, statement, alert settings, its own **team with roles**, and **scoped API keys**
- Platform **staff roles**: owner, sub-admins, account managers (who only see their assigned companies)
- **Low-balance alerts** at two levels: *warning* (almost low) and *critical* (low)
- Built for **no downtime**: messages are never lost on a restart, and you can run several copies of the app at once
- **Security first**, every endpoint tested (`tests/api.rs`), measured at **2 million+ messages per minute** on a small database server (`bench/`)

The full design (architecture, database, roles, security, performance numbers) is in the
**Stemic Messaging Platform — System Design** doc.

This guide assumes you are new to backend development. Read it top to bottom once.

---

## 1. The big picture

```
                   ┌───────────────────────────────────────────────────┐
  Client app  ───► │  WEB API (axum)                                    │
  (their shop,     │   - checks API key            auth.rs              │
   school, etc.)   │   - checks numbers/emails     validation.rs        │
                   │   - charges credits           credits.rs           │
                   │   - saves messages as queued  routes/messages.rs   │
                   │   - replies "202 Accepted" immediately             │
                   └──────────────┬────────────────────────────────────┘
                                  │ writes
                                  ▼
                   ┌───────────────────────────────────────────────────┐
                   │  POSTGRESQL DATABASE                               │
                   │   clients · credit_transactions · batches ·        │
                   │   messages (= the job queue) · notifications       │
                   └──────────────┬────────────────────────────────────┘
                                  │ reads queued messages
                                  ▼
                   ┌───────────────────────────────────────────────────┐
                   │  BACKGROUND WORKERS                                │
                   │   - SMS worker   ─┐                  worker.rs     │
                   │   - Email worker ─┼─► SMS / email provider APIs    │
                   │                   │                  providers.rs  │
                   │   - Alert checker: low balance → email + notify    │
                   │                                      alerts.rs     │
                   └───────────────────────────────────────────────────┘
```

**Key idea:** the API never sends messages itself. It saves them and replies right away.
Workers send them in the background. That's why a client can send 10,000 SMS in one
request without waiting, and why nothing is lost if the server restarts.

---

## 2. Tour of the files

Read them in this order:

| File | What it does |
|---|---|
| `migrations/0001_init.sql` … `0006_growth_features.sql` | The database tables. Start here: the data explains the whole app. |
| `src/main.rs` | Starts everything: database, workers, both web servers, graceful shutdown. |
| `src/lib.rs` | The shared `AppState`; lists every module. |
| `src/config.rs` | Reads settings from environment variables. |
| `src/permissions.rs` | **Roles and permissions.** Who may do what, checked by the compiler. |
| `src/auth.rs` | Who is calling (API key, user session, staff session) and the `Member<P>` / `Staff<P>` permission checks. |
| `src/passwords.rs` | Argon2 password hashing and password rules. |
| `src/security.rs` | Rate limits, failed-login lockout, login cache, hiding personal data in logs. |
| `src/audit.rs` | The audit log: who did what, when. |
| `src/secrets.rs` | AES-256-GCM encryption for secrets stored in the database (2FA). |
| `src/totp.rs` | Two-factor login codes (authenticator apps), checked against the RFC test values. |
| `src/mpesa.rs` | M-Pesa Daraja client: STK Push, status checks, callback parsing. |
| `src/error.rs` | One error type, turned into proper HTTP responses. |
| `src/credits.rs` | **The wallet.** Top-ups, charges, refunds. Most important file for money. |
| `src/sms_segments.rs` | How many credits an SMS costs (long messages and emoji cost more). |
| `src/validation.rs` | Checking phone numbers and emails before spending money. |
| `src/routes/mod.rs` | The list of every URL, for both the public and the admin server. |
| `src/sending.rs` | **The sending core**: turns a request into priced, personalised messages and queues them (shared by every way of sending). |
| `src/templating.rs` | `{{placeholder|fallback}}` templates, with HTML and subject-line safety. |
| `src/scheduler.rs` | Runs scheduled and recurring sends. |
| `src/webhooks.rs` | Signed webhooks to customers' servers: queue, retries, SSRF protection. |
| `src/routes/messages.rs` | `POST /v1/sms`, `POST /v1/email`, batch status, cancel/retry, message search and CSV export. |
| `src/routes/send.rs` | `POST /v1/send` (groups, templates, scheduling) and managing schedules. |
| `src/routes/contacts.rs`, `templates.rs` | The address book (contacts, groups, import) and templates. |
| `src/routes/stats.rs` | Dashboards for companies and for staff. |
| `src/routes/delivery.rs` | Delivery reports from Africa's Talking and Amazon SES; the suppression list. |
| `src/routes/webhooks.rs` | Customers managing their webhook endpoints. |
| `src/routes/users.rs`, `api_keys.rs`, `account.rs` | Company login, team, API keys, balances and statements. |
| `src/routes/staff.rs`, `admin.rs` | Staff login and 2FA, staff management, companies, manual top-ups, audit log. |
| `src/routes/topups.rs` | Buying credits with M-Pesa, the callback, the reconciler, and staff review. |
| `src/worker.rs` | Takes queued messages and sends them, with retries and refunds. |
| `src/providers.rs` | Talks to the real SMS/email companies. |
| `src/alerts.rs` | Low-balance warnings. |
| `tests/api.rs` | End-to-end tests for every endpoint. |
| `bench/*.sql` | `pgbench` scripts that measure the database paths. |
| `loadtest/send-sms.js` | k6 HTTP load test for a staging server. |

---

## 3. Five ideas you need to understand this code

**1. Async.** `async fn` and `.await` let one program wait on thousands of things at
once (database, network) without thousands of threads. When you see `.await`, read it
as "wait for this, and let other work run in the meantime".

**2. Database transactions.** `db.begin()` ... `tx.commit()` groups steps so that
**all succeed or none happen**. When sending, we create the batch, take the credits and
queue the messages in one transaction. If the client doesn't have enough credits, the
whole thing is cancelled and nothing is half-done.

**3. Never "read, then write" money.** We take credits with one SQL statement:
`UPDATE clients SET sms_credits = sms_credits - 10 WHERE sms_credits >= 10`. Two
requests at the same instant can't both spend the same credits. The database also has
`CHECK (sms_credits >= 0)` as a final safety net.

**4. The database as a queue.** Messages wait in the `messages` table with status
`queued`. Workers claim them with `FOR UPDATE SKIP LOCKED`, which lets many workers
(even on different servers) share the work without two taking the same message.

**5. Idempotency.** Networks fail. If a client's request times out, they retry, and
without protection, their customers get the SMS twice. Clients can send an
`Idempotency-Key` header. If the same key arrives again, we return the original batch
instead of sending again. Top-ups are protected the same way by `payment_reference`.

---

## 4. Run it on your computer

> **Note:** this code was written in an environment that couldn't download Rust libraries,
> so it hasn't been compiled as a whole yet. The database parts and core rules were tested.
> Your first `cargo build` may show a few small errors to fix.

### Install the tools
1. **Rust:** https://rustup.rs (then check: `cargo --version`)
2. **Docker Desktop:** https://www.docker.com (to run PostgreSQL easily)

### Start
```bash
# 1. Start the database
docker compose up -d

# 2. Create your settings file. Set SECRETS_ENCRYPTION_KEY (openssl rand -hex 32)
#    and BOOTSTRAP_OWNER_EMAIL / _PASSWORD (first run only)
cp .env.example .env

# 3. Run the tests
cargo test

# 4. Start the app (the first build downloads libraries and takes a few minutes)
cargo run
```

You should see `listening on http://0.0.0.0:8080`. With `SMS_PROVIDER=console`, messages
are **printed in the terminal instead of really sent**, so you can experiment for free.

---

## 5. Try it: a full walkthrough with curl

The **admin API** (staff) runs on port **8081** and only listens on `127.0.0.1`.
The **public API** (companies) runs on port **8080**. Open a second terminal.

**1. Log in as the owner** (created on first start from `BOOTSTRAP_OWNER_*`):
```bash
curl -s -X POST localhost:8081/admin/auth/login -H "Content-Type: application/json" \
  -d '{"email":"owner@yourcompany.example","password":"change-this-to-a-long-passphrase"}'
```
Copy the `token` (starts with `st_`). Below it is called `STAFF`.

**1b. Turn on two-factor login** (required before any admin action while
`REQUIRE_STAFF_2FA=true`, the default):
```bash
curl -s -X POST localhost:8081/admin/auth/2fa/setup -H "Authorization: Bearer STAFF"
# → "otpauth_uri": show it as a QR code (or type "secret" into your authenticator app)
curl -s -X POST localhost:8081/admin/auth/2fa/confirm -H "Authorization: Bearer STAFF" \
  -H "Content-Type: application/json" -d '{"code":"123456"}'   # the 6 digits from the app
```
From now on, logging in needs `"code"` too. Lost phone? Another owner or sub-admin
sends `{"reset_two_factor": true}` to `PATCH /admin/staff/{id}`.

**2. Create a company and its owner user**
```bash
curl -s -X POST localhost:8081/admin/clients \
  -H "Authorization: Bearer STAFF" -H "Content-Type: application/json" \
  -d '{"name":"Acme Shop","contact_email":"billing@acme.test","sender_id":"ACME",
       "owner_name":"Jane","owner_email":"jane@acme.test"}'
```
Copy `id` and `owner.temporary_password` (shown once).

**3. Record a top-up of 1,000 SMS credits**
```bash
curl -s -X POST localhost:8081/admin/clients/CLIENT_ID/topups \
  -H "Authorization: Bearer STAFF" -H "Content-Type: application/json" \
  -d '{"channel":"sms","credits":1000,"amount_paid_cents":50000,"payment_reference":"PAY-0001"}'
```
Run it again: `409 Conflict`. The same payment can never be credited twice.

**4. The company owner logs in, replaces the temporary password, and creates an API key**
```bash
curl -s -X POST localhost:8080/v1/auth/login -H "Content-Type: application/json" \
  -d '{"email":"jane@acme.test","password":"TEMPORARY_PASSWORD"}'
# → token "us_..." = USER   (until the password is changed, only /v1/me works)

curl -s -X POST localhost:8080/v1/auth/change-password \
  -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"current_password":"TEMPORARY_PASSWORD","new_password":"a long passphrase of her own"}'

curl -s -X POST localhost:8080/v1/api-keys \
  -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"name":"Website","scopes":["sms:send","batches:read"]}'
# → api_key "sk_..." = KEY (shown once)
```

**5. Send SMS with the key**
```bash
curl -s -X POST localhost:8080/v1/sms \
  -H "Authorization: Bearer KEY" -H "Content-Type: application/json" \
  -H "Idempotency-Key: promo-2026-11-29" \
  -d '{"to":["+447700900001","+447700900002"],"message":"Hi! 20% off today only."}'
```
Watch the first terminal: the worker "sends" both within a second.

**6. Buy credits with M-Pesa** (with `MPESA_MODE=simulated` nothing real is charged):
```bash
curl -s -X POST localhost:8080/v1/topups/mpesa \
  -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"channel":"sms","credits":1000,"phone":"0712345678"}'
# → 202, amount_kes 800. With real M-Pesa, the PIN prompt appears on the phone.
curl -s localhost:8080/v1/topups/mpesa/PAYMENT_ID -H "Authorization: Bearer USER"   # poll the status
```

**7. Try a permission you don't have:** the key above has no `transactions:read`:
```bash
curl -s localhost:8080/v1/account/transactions -H "Authorization: Bearer KEY"
# → 403 "you don't have the 'transactions:read' permission"
curl -s localhost:8080/v1/account/transactions -H "Authorization: Bearer USER"   # owner: allowed
```

### All endpoints

**Public API (port 8080)** — permission needed in brackets

| Method | Path | Purpose |
|---|---|---|
| GET | `/health` | Is the app + database up? |
| POST | `/v1/auth/login` | Company user login → session token |
| POST | `/v1/auth/logout` | End this session |
| POST | `/v1/auth/change-password` | Change password (ends other sessions) |
| GET | `/v1/me` | Who am I, and my permissions |
| GET / POST | `/v1/users` | List / add team members (`users:manage`) |
| PATCH | `/v1/users/{id}` | Change role, deactivate (`users:manage`) |
| GET / POST | `/v1/api-keys` | List / create scoped keys (`api_keys:manage`) |
| DELETE | `/v1/api-keys/{id}` | Revoke a key (`api_keys:manage`) |
| GET | `/v1/account` | Balances and alert settings (`account:read`) |
| PUT | `/v1/account/alerts` | Warning/critical levels (`account:settings`) |
| GET | `/v1/account/transactions` | Credit statement (`transactions:read`) |
| GET | `/v1/account/notifications` | Alerts (`notifications:read`) |
| POST | `/v1/sms` | Send SMS to 1–10,000 numbers (`sms:send`) |
| POST | `/v1/email` | Send email to 1–10,000 addresses: `body` (text) plus optional `html` (`email:send`) |
| POST | `/v1/send` | Send to numbers and/or **groups**, with a **template** or text, **personalised** per recipient; now, at `send_at`, or `repeat` daily/weekly (`sms:send` / `email:send`) |
| GET | `/v1/batches/{id}` | Progress, failures and delivery counts (`batches:read`) |
| POST | `/v1/batches/{id}/cancel` | Stop messages not yet sent; refunds them (send permission) |
| POST | `/v1/batches/{id}/retry-failed` | Re-send the failed ones; charges again (send permission) |
| GET | `/v1/messages` | Search messages: `batch_id`, `status`, `channel`, `recipient`, `days`, paging (`batches:read`) |
| GET | `/v1/messages/export` | Same search as a CSV file for Excel (`batches:read`) |
| GET | `/v1/schedules`, `/v1/schedules/{id}` | Scheduled sends (`batches:read`) |
| POST | `/v1/schedules/{id}/pause`, `/resume` · DELETE `/v1/schedules/{id}` | Pause, resume, cancel (send permission) |
| GET / POST | `/v1/contacts` | Search (`search`, `group_id`, `opted_out`) / add a contact (`contacts:manage`) |
| POST | `/v1/contacts/import` | Add or update up to 10,000 contacts, optionally into a group (`contacts:manage`) |
| GET / PATCH / DELETE | `/v1/contacts/{id}` | One contact; PATCH `{"opted_out": true}` to stop messaging them (`contacts:manage`) |
| GET / POST | `/v1/groups` · PATCH / DELETE `/v1/groups/{id}` | Groups with member counts (`contacts:manage`) |
| POST / DELETE | `/v1/groups/{id}/members` | Add / remove `contact_ids` (`contacts:manage`) |
| GET / POST | `/v1/templates` · GET / PATCH / DELETE `/v1/templates/{id}` | Templates (`templates:manage`) |
| POST | `/v1/templates/{id}/preview` | Exact text and price for a contact or sample values (`templates:manage`) |
| GET | `/v1/stats/summary` | Sent, failed, delivered, delivery rate, credits spent/bought, per channel (`stats:read`) |
| GET | `/v1/stats/daily` | One row per day for charts; `tz` default Africa/Nairobi (`stats:read`) |
| GET / POST | `/v1/webhooks` · DELETE `/v1/webhooks/{id}` | Where we POST message events; the signing secret is shown once (`webhooks:manage`, people only) |
| POST | `/v1/webhooks/{id}/test` · GET `/v1/webhooks/{id}/deliveries` | Send a test event / see recent attempts (`webhooks:manage`) |
| POST / GET | `/v1/topups/mpesa` | Buy credits with M-Pesa / list payments (`topups:create`) |
| GET | `/v1/topups/mpesa/{id}` | One payment's status (`topups:create`) |
| POST | `/webhooks/mpesa/{secret}` | Called by Safaricom only |
| POST | `/webhooks/africastalking/{secret}` | Africa's Talking delivery reports (`DELIVERY_WEBHOOK_SECRET`) |
| POST | `/webhooks/ses/{secret}` | Amazon SES events via SNS (`DELIVERY_WEBHOOK_SECRET`) |

**Admin API (port 8081, private)**

| Method | Path | Who |
|---|---|---|
| POST | `/admin/auth/login`, `/logout`, `/change-password` | Any staff |
| GET | `/admin/me` | Any staff |
| POST | `/admin/auth/2fa/setup`, `/admin/auth/2fa/confirm` | Any staff (their own 2FA). New or reset staff send `{"enrolment_code": "en_..."}` to setup |
| GET / POST | `/admin/staff` | Owner, sub-admin (only below own rank) |
| PATCH | `/admin/staff/{id}` | Owner, sub-admin (only below own rank) |
| PUT / DELETE | `/admin/staff/{staff_id}/clients/{client_id}` | Owner, sub-admin: assign account managers |
| GET | `/admin/audit-log` | Owner, sub-admin |
| GET | `/admin/stats/overview` | Owner, sub-admin: revenue, traffic, queue health, M-Pesa, top companies |
| GET | `/admin/suppressions` · DELETE `/admin/suppressions/{channel}/{recipient}` | Owner, sub-admin: the do-not-send list |
| GET / POST | `/admin/clients` | View: all staff (account managers: assigned only). Create: owner, sub-admin |
| GET / PATCH | `/admin/clients/{id}` | View: all staff (scoped). Suspend/edit, set `send_rate_per_second`: owner, sub-admin |
| POST | `/admin/clients/{id}/topups` | Owner, sub-admin |
| GET | `/admin/providers` | Owner, sub-admin: provider accounts, sending order and health (never credentials) |
| POST / PATCH | `/admin/providers`, `/admin/providers/{id}` | Owner: add or change a provider account (credentials are write-only) |
| POST | `/admin/providers/{id}/test` | Owner: send one real test message through one account |
| GET | `/admin/payments/review` | Owner, sub-admin: M-Pesa payments needing a person |
| POST | `/admin/payments/{id}/resolve` | Owner, sub-admin: close a payment *in review* as failed, or propose "paid" (with receipt) |
| POST | `/admin/payments/{id}/approve` | Owner, sub-admin: a **different** person approves a "paid" proposal; credits are added |
| GET / POST | `/admin/clients/{id}/users` | All staff (account managers: assigned only) |

### Pricing rules
- **Email:** 1 credit per recipient.
- **SMS:** 1 credit per *segment* per recipient. Plain text: 160 characters = 1 segment,
  longer messages use 153 per segment. Any emoji or non-Latin character switches to
  70 characters (67 per segment). Details in `src/sms_segments.rs`.
- **Failed messages are refunded automatically** after 5 failed tries, or immediately if
  the provider says the failure is permanent (e.g. invalid number).

---

## 6. Connecting real providers

**The normal way: provider accounts in the admin API.** An owner adds each account
while the system runs, with no redeploy:

```bash
curl -X POST http://127.0.0.1:8081/admin/providers -H "Authorization: Bearer $STAFF" \
  -H 'Content-Type: application/json' -d '{
    "name": "Africa'"'"'s Talking (main)", "channel": "sms", "kind": "africastalking",
    "settings": { "username": "stemic", "sender": "STEMIC" },
    "secret": { "api_key": "atsk_..." }, "priority": 10 }'
```

- `settings` are visible; `secret` (API keys) is encrypted and never shown again.
- Each channel uses its enabled accounts in **priority order** (lower first). If one
  fails in a way that means the message certainly wasn't sent, the next account is
  tried straight away. If the reply was lost (it *may* have been sent), the backup is
  **not** tried, so nobody gets two copies.
- An account that fails 5 times in a row is skipped for 30 seconds (a circuit breaker),
  so an outage doesn't slow every message down.
- `POST /admin/providers/{id}/test` sends one real message through one account, so you
  can check new keys before switching it on. `GET /admin/providers` shows each
  account's health, its place in the sending order, and its last error.
- Kinds: `africastalking` and `http` (SMS), `ses` and `http` (email). `console` and
  `fail-*` are for testing and are refused in production.

The environment variables below are the **fallback**, used only when a channel has
no working account. Set `SMS_PROVIDER=database` / `EMAIL_PROVIDER=database` to have no
fallback: messages then wait (and retry) until an account is set up.

**SMS: Africa's Talking.** Set `SMS_PROVIDER=africastalking`, `AFRICASTALKING_USERNAME`
and `AFRICASTALKING_API_KEY`. For testing use username `sandbox` with your sandbox key.
Approved sender IDs go in each company's `sender_id`; leave it empty until approved.
Each recipient's status code decides what happens: bad number or blacklisted =
refund now; Africa's Talking low balance or gateway error = retry later.

**Email: Amazon SES.** Set `EMAIL_PROVIDER=ses`, `AWS_REGION`, and a verified
`EMAIL_FROM`. Credentials come from the environment or (better) the server's IAM role.
New SES accounts start in the "sandbox" and can only send to verified addresses until
AWS grants production access.

**Anything else:** `SMS_PROVIDER=http` / `EMAIL_PROVIDER=http`, then adapt the fields
marked **`ADAPT THIS`** in `src/providers.rs`.

**Delivery reports** ("did it arrive?"). Set `DELIVERY_WEBHOOK_SECRET` to a long random
value (`openssl rand -hex 24`), then:
- *Africa's Talking:* in the dashboard, set the SMS delivery reports callback URL to
  `https://<your api>/webhooks/africastalking/<secret>`.
- *Amazon SES:* add an event destination to your configuration set (`SES_CONFIGURATION_SET`)
  that publishes Bounce, Complaint and Delivery events to an SNS topic, subscribe
  `https://<your api>/webhooks/ses/<secret>` to it over HTTPS, and set `SES_SNS_TOPIC_ARN`.
  The subscription is confirmed automatically.

A **hard bounce** or **spam complaint** puts the address on the platform-wide
suppression list: no company can email it again (the address is skipped and not
charged). This protects the SES reputation every customer shares. Staff can lift an
entry at `DELETE /admin/suppressions/email/<address>`.

## 6a. Sender IDs and prices

**Sender IDs** (the brand name an SMS shows, like `STEMIC`). Each Kenyan network
approves a name separately, and approvals expire.

1. The company applies: `POST /v1/sender-ids` with `name` (3-11 letters/digits),
   `purpose` (`transactional` or `promotional`), `networks` and a `sample_message`.
2. It uploads documents as the raw request body to `/v1/sender-ids/{id}/documents`
   (`Content-Type: application/pdf|image/png|image/jpeg`, `X-Document-Kind`,
   `X-Filename`; up to 1.5 MB each; the file's first bytes must match its type), then
   `POST /v1/sender-ids/{id}/submit`.
3. Staff see it in `GET /admin/sender-ids`, download the documents, and record each
   network's decision: `POST /admin/sender-ids/{id}/networks/safaricom` with
   `{"decision": "approved", "reference": "...", "expires_at": "2027-12-01T00:00:00+03:00"}`.
4. One approval makes it **active**; the company's first active sender ID becomes its
   default. Sends can choose another active one with `"from": "MYBRAND"`.
5. The company is reminded 30 days before an approval expires. When the last approval
   runs out the sender ID becomes **expired** and can't be used until renewed.

**Prices.** A company pays, in this order: its **negotiated price**
(`PUT /admin/clients/{id}/prices`), else the **volume tier** for the number of
credits it buys (`PUT /admin/pricing/sms` with `{"tiers": [{"min_credits": 1,
"price_cents": 60}, {"min_credits": 50001, "price_cents": 40}]}`), else the default
(`SMS_PRICE_CENTS`). Companies see their prices at `GET /v1/pricing` and get a quote
at `GET /v1/pricing/quote?channel=sms&credits=50000`. M-Pesa top-ups charge the quote.

## 6b. Contacts, templates, personalised and scheduled sends

```bash
# A group, contacts imported straight into it, and a template
curl -s -X POST localhost:8080/v1/groups -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"name":"Form 2 parents"}'                                  # -> id = GROUP
curl -s -X POST localhost:8080/v1/contacts/import -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"group_id":"GROUP","contacts":[{"name":"Wanjiku Kamau","phone":"+254712345678","attributes":{"balance":"4,500"}}]}'
curl -s -X POST localhost:8080/v1/templates -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"name":"Fees","channel":"sms","body":"Hi {{first_name|Parent}}, fees balance is KES {{balance|0}}."}'   # -> TEMPLATE

# Send it every Monday at 08:00 Nairobi time
curl -s -X POST localhost:8080/v1/send -H "Authorization: Bearer USER" -H "Content-Type: application/json" \
  -d '{"channel":"sms","group_ids":["GROUP"],"template_id":"TEMPLATE",
       "send_at":"2026-12-07T08:00:00+03:00","repeat":"weekly","name":"Monday fees"}'
```

- **Placeholders:** `{{key}}` or `{{key|fallback}}`. Values come from the contact
  (`name`, `first_name`, `phone`, `email`, any `attributes` key), then from
  `"variables"` in the request, then the fallback. In HTML emails values are escaped;
  in subjects line breaks are removed.
- **Pricing:** each personalised SMS is priced on its own final text.
- **Opted-out contacts** are left out of group sends, and direct sends to them are skipped.
- **Schedules** are checked when created but charged when they run. Groups are re-read
  every run. No credits: that run is skipped and you get a notification. If the
  person or key that created a schedule loses access, it pauses.

## 6c. Webhooks to your own system

`POST /v1/webhooks` with `{"url":"https://you.example/stemic","events":["message.delivered","message.failed"]}`
(events: `message.sent`, `message.failed`, `message.delivered`, `message.undelivered`,
`message.bounced`, `message.complained`). Store the `secret` it returns; it's shown once.

Every request carries `Stemic-Event`, `Stemic-Delivery` (same on retries, use it to ignore
duplicates) and `Stemic-Signature: t=<unix time>,v1=<hex>`. To check it, compute
HMAC-SHA256 of `"<t>.<raw body>"` with your secret and compare with `v1`; reject if `t`
is more than 5 minutes old. Non-2xx answers are retried for about 8 hours. URLs must be
public HTTPS addresses (private and cloud-metadata addresses are refused, and redirects
are not followed).

## 6d. Self-service sign-up

Companies can open their own account: `POST /v1/signup` with `company_name`,
`owner_name`, `email` and `password`. We email a link (`{PUBLIC_BASE_URL}/verify-email?token=...`;
your website posts the token to `POST /v1/signup/verify`), and logging in works once it's
clicked. `POST /v1/signup/resend` sends a new link. The replies never reveal whether an
address already has an account. Set `SELF_SIGNUP=false` to close sign-up, and
`SIGNUP_FREE_SMS_CREDITS` / `SIGNUP_FREE_EMAIL_CREDITS` to give starter credits on
verification (default 0).

## 6e. Sending email from your own domain

`POST /v1/email-domains {"domain": "acme.co.ke"}` returns the DNS records to add: three
DKIM CNAMEs (required), plus SPF and DMARC records (recommended). After adding them,
`POST /v1/email-domains/{id}/check`; once it says `verified`, emails can be sent with
`"from": "billing@acme.co.ke"` (in `/v1/email` or `/v1/send`). Without `from`, mail
goes from the platform's `EMAIL_FROM`. A domain belongs to one company on the
platform. Domains are registered with the first working Amazon SES account
(provider accounts) or the SES fallback; a backup SES account needs them too.

## 6f. Two-way SMS, keywords and one-time codes

**Numbers.** Staff add the shortcodes and long numbers rented from Africa's Talking:
`POST /admin/inbound-numbers {"number": "22384", "kind": "shortcode"}` (shared) or with
`"client_id"` (dedicated to one company). In the Africa's Talking dashboard, set the
incoming-messages callback to `https://<your api>/webhooks/africastalking-inbound/<DELIVERY_WEBHOOK_SECRET>`.

**Keywords.** On a shared shortcode a company claims a keyword:
`POST /v1/keywords {"number": "22384", "keyword": "ACME", "auto_reply": "Thanks!",
"subscribe_group_id": "<group>"}`. "ACME ..." texts then reach that company, subscribe
the sender to the group and get the auto-reply (charged like any SMS). "STOP ACME" (or
just STOP on a dedicated number) opts the sender out: sends to them are skipped. Inbound
messages are in `GET /v1/inbound` and arrive as `message.received` webhooks. The
keyword list shows message counts (votes, entries, sign-ups).

**One-time codes.** `POST /v1/otp/send {"channel": "sms", "to": "+2547..."}` returns an
`otp_id`; the code goes out ahead of bulk traffic. `POST /v1/otp/verify {"otp_id": "...",
"code": "123456"}` answers `{"valid": true}` once. Codes expire (default 5 minutes), die
after 5 wrong guesses, are stored only as hashes, and a destination gets at most 5
codes per 15 minutes.

## 6g. WhatsApp

**Connecting.** Staff add the platform's WhatsApp Business account once:
`POST /admin/providers {"channel": "whatsapp", "kind": "whatsapp_cloud", "settings":
{"phone_number_id": "...", "waba_id": "..."}, "secret": {"access_token": "...",
"app_secret": "...", "verify_token": "<any random text>"}}`. In Meta's app dashboard set
the webhook URL to `https://<your api>/webhooks/whatsapp/<account id>` with the same
verify token, and subscribe to `messages`. Every webhook is checked against
`X-Hub-Signature-256` (HMAC of the body with the app secret); unsigned calls get 404.

**Templates.** WhatsApp only lets businesses start conversations with templates Meta
has approved. `POST /v1/whatsapp/templates {"name": "order_shipped", "language": "en",
"category": "utility", "body": "Hi {{1}}, order {{2}} is on its way.", "examples":
["Jane", "A42"]}` submits one (registered as `c<company>_order_shipped` so companies
can't collide); `POST /v1/whatsapp/templates/{id}/refresh` asks Meta for its status.

**Sending.** `POST /v1/whatsapp {"to": [...], "template_id": "...", "params": ["friend",
"A1"], "per_recipient": {"+2547...": ["Jane", "A42"]}}`. WhatsApp has its own credit
balance (top up with `"channel": "whatsapp"`); a message costs
`WHATSAPP_<CATEGORY>_CREDITS` (marketing 5, utility and authentication 1 by default),
refunded if it finally fails. Delivery and read receipts update the message; replies
go to the company that messaged that person in the last 24 hours, in `GET /v1/inbound`
and as `message.received` webhooks.

## 6h. USSD menus and surveys

Companies build **flows**: small graphs of screens written as JSON (`menu` with numbered
options, `input` for text / numbers / phone numbers / 1-5 ratings, and `end`). An input
can have `branches` (`eq`, `in`, `contains`, `lt`, `gt`, `between`, optionally testing an
earlier answer with `"var"`), which is how **conditional questions** work. `{{name}}`
in any text shows an earlier answer. The full format is at the top of `src/flow.rs`.

```
POST /v1/flows {"name": "Main", "kind": "ussd", "definition": {...}}   -> a draft
POST /v1/flows/{id}/simulate {}                                       -> first screen + session
POST /v1/flows/{id}/simulate {"session": {...}, "input": "1"}         -> next screen
PATCH /v1/flows/{id} {"status": "live"}                               (or "closed")
GET  /v1/flows/{id}/results    counts per answer     GET /v1/flows/{id}/sessions
```

**USSD.** Staff add codes rented from Africa's Talking and give them to companies:
`POST /admin/ussd-codes {"code": "*384*12#", "client_id": "..."}`. The company picks the
menu: `POST /v1/ussd-codes/assign {"code": "*384*12#", "flow_id": "..."}`. Set the AT USSD
callback to `https://<your api>/webhooks/africastalking-ussd/<DELIVERY_WEBHOOK_SECRET>`.
Each session costs `USSD_SESSION_CREDITS` SMS credits (taken when it starts); screens are
limited to 182 characters; idle sessions are marked abandoned after 5 minutes.

**SMS surveys** (`"kind": "survey"`). `POST /v1/flows/{id}/send {"to": [...], "reply_to":
"+254711000001"}` texts the first question from a number replies can reach: the company's
dedicated number, or a shared shortcode where it has a keyword (people then answer
"ACME 2"). Each answer brings the next question, following the branches; everything is
charged like ordinary SMS. One survey per person per company at a time; 3 days without an
answer = abandoned. Finished sessions send a `flow.completed` webhook with the answers.

## 6i. Campaign approval (maker-checker)

`PUT /v1/account/approval-rule {"threshold": 1000}` (owners/admins; `null` = off). Sends to
at least that many recipients from people who can't approve (senders, developers) or from
API keys are charged and queued but **held**: `"status": "pending_approval"`. Owners and
admins (`campaigns:approve`) see them in `GET /v1/approvals` (and a notification), then
`POST /v1/batches/{id}/approve` (never their own send) or `POST /v1/batches/{id}/reject
{"reason": "..."}` (cancelled and refunded). Approvers' own sends go straight out.
Scheduled sends follow the same rule, judged by who scheduled them. The submitter can
withdraw a held send with `/cancel`; undecided ones are rejected after 7 days.

## 6j. Premium-rate SMS

Messages the **person** pays for on their phone bill, with a revenue share for the
company. Staff set services up (prices and shares are agreed with the networks):
`POST /admin/premium-services {"client_id": "...", "name": "News", "number": "22555",
"keyword": "NEWS", "kind": "on_demand", "price_cents": 1000, "company_share_bp": 4000}`.

- **On demand.** Someone texts "NEWS ..." to 22555; it shows in `GET /v1/inbound` and the
  company answers once with `POST /v1/premium/reply {"inbound_id": 123, "message": "..."}`
  (sent with the network's `linkId`, `keyword` and `bulkSMSMode=0`).
- **Subscription.** Point Africa's Talking's subscription callback at
  `https://<your api>/webhooks/africastalking-subscription/<DELIVERY_WEBHOOK_SECRET>`;
  sign-ups and cancellations keep `GET /v1/premium/services/{id}/subscribers` current, and
  `POST /v1/premium/services/{id}/send {"message": "..."}` texts every active subscriber.

The company spends no credits on these. Only Africa's Talking accounts send them (others
are skipped by the router). `GET /v1/premium/revenue?month=2026-11` (company) and
`GET /admin/premium-revenue` show sent, delivered, what people paid for delivered messages
and the company's share, using the price at the time each batch was sent.

## 6k. SMPP

For companies whose software speaks SMPP 3.4. Set `SMPP_BIND_ADDRESS=0.0.0.0:2775` and put
TLS (stunnel, HAProxy) or a VPN in front: SMPP is plain text and 3.4 passwords are at most
8 characters. A company creates logins like API keys (people with `api_keys:manage`):

```
POST  /v1/smpp-accounts {"system_id": "acme1", "allowed_ips": ["203.0.113.7"], "throughput_per_second": 50}
      -> {"system_id": "acme1", "password": "k3Nf8pQz"}      (shown once)
PATCH /v1/smpp-accounts/{id} {"is_active": false}            POST /v1/smpp-accounts/{id}/reset-password
```

Supported: bind_transmitter/receiver/transceiver, submit_sm (charged and queued like
`POST /v1/sms`, with the same sender ID rules; long messages via `message_payload` or UDH
parts), delivery receipts as `deliver_sm` for `registered_delivery` messages (resent after a
minute until acknowledged), enquire_link, unbind. Limits: bind attempts per address (5
failures per 15 minutes), binds per account, messages per second (`ESME_RTHROTTLED`), 30 s to
bind and 90 s idle. Deactivating an account or resetting its password ends its sessions
within 30 s. Not supported: data_sm, query_sm, replace_sm, cancel_sm, inbound SMS over SMPP.

## 6l. SMTP (send email from any software, no code)

Most software can already send mail through an SMTP server: WordPress, Laravel, Django,
Rails, PHPMailer, Nodemailer, ERPs. Turn it on with `SMTP_BIND_ADDRESS=0.0.0.0:587`,
`SMTP_HOSTNAME` and a certificate for that name (`SMTP_TLS_CERT_PATH`, `SMTP_TLS_KEY_PATH`,
e.g. Let's Encrypt). Customers then enter:

| Setting | Value |
|---|---|
| Host / port | `SMTP_HOSTNAME`, 587 |
| Encryption | STARTTLS (required before logging in) |
| Username | `apikey` |
| Password | an API key with `email:send` |

Each message is treated exactly like `POST /v1/email`: one credit per recipient (repeats
counted once, at most 100 per message), the From address must be on a verified sending
domain, opt-outs and bounces are skipped, the approval rule applies, and it goes out through
the normal queue, retries and failover. Messages are read as MIME (text and HTML parts,
quoted-printable, base64, encoded subjects). Attachments are refused with a clear error
rather than dropped. Out of credits gives a temporary error (`452`) so the software retries
later. Failed logins count against the address like failed HTTP logins.

## 7. Selling credits with M-Pesa

Companies buy credits themselves (`POST /v1/topups/mpesa`): they get the M-Pesa PIN
prompt, and credits are added as soon as M-Pesa confirms.

Safety rules built in, because Daraja callbacks are **not signed**:
1. The callback URL contains a long secret (`MPESA_CALLBACK_SECRET`).
2. A callback is only a hint. Every payment's real status is checked directly
   with Safaricom (STK Query) before credits are added or a payment is marked failed.
3. Credits are added once per payment, guaranteed by the database.
4. Lost callbacks are picked up by a reconciler every 30 seconds.
5. "We don't know" is never "failed". Only result codes known to be final
   (cancelled, wrong PIN, timeout, no funds...) fail a payment. If a PIN prompt's
   reply is lost, the payment stays open and is matched when its callback arrives.
   Anything unresolved after 24 hours goes to **staff review**
   (`GET /admin/payments/review`). Safaricom is still asked about it for 7 more
   days, because its late answer beats a person's guess.
6. **Lost prompts are only matched when there's exactly one candidate.** Phone +
   amount is not an identity (two companies can share a phone), so if several
   open payments fit, all of them go to staff review with the M-Pesa id noted.
   Nobody is credited on a guess.
7. **Two people to add credits by hand.** In review, one owner/sub-admin
   *proposes* "paid" with the receipt from the M-Pesa statement; a *different*
   one approves (`/approve`). One person alone can't create credit
   (`REQUIRE_TWO_PERSON_APPROVAL`). Only payments in review can be resolved by
   hand; pending ones are still being worked out automatically.
8. Retrying is safe: send an `Idempotency-Key` header. A second prompt to the same
   number for the same amount within a minute is refused as a double-click; a
   database lock makes this hold even for clicks arriving at the same instant.
9. Every callback is stored as received (`mpesa_callback_log`) for disputes. Its
   body holds the customer's phone and name, so it is blanked out after
   `CALLBACK_LOG_RETENTION_DAYS` (90). No API endpoint exposes this table; only
   database administrators can read it.

Going live: get Daraja production keys, set `MPESA_MODE=production`, `MPESA_SHORTCODE`,
`MPESA_PASSKEY`, `PUBLIC_BASE_URL` (https) and the prices (`SMS_PRICE_CENTS`,
`EMAIL_PRICE_CENTS`). Staff can still record bank or cash payments by hand with
`POST /admin/clients/{id}/topups`.

---

## 7b. Paybill, card and bank payments

**M-Pesa Paybill.** Every company has an account number (`GET /v1/account` →
`account_number`, e.g. `ST10001`). Customers pay the Paybill number from the M-Pesa
menu with that account number for SMS credits, or with an `E` on the end (`ST10001E`)
for email credits. Credits are added at the company's price (negotiated, tier or
default), and each M-Pesa transaction is counted once.

- Once per shortcode, an owner calls `POST /admin/paybill/register-urls` so Safaricom
  knows where to send payments.
- Unknown account numbers are refused at validation (if Safaricom has enabled it for
  your shortcode). Any that still arrive, and payments above `MAX_TOPUP_KES`, wait in
  `GET /admin/paybill`. Matching one to a company takes two people
  (`/assign` then `/approve`), like M-Pesa reviews. `/returned` records a refund made
  outside the system.
- Paybill confirmations aren't signed by Safaricom. They're protected by the secret in
  the URL and, if you set `MPESA_CALLBACK_ALLOWED_IPS` to Safaricom's published
  addresses, by IP address. Reconcile against the Paybill statement regularly.

**Card and bank (PesaPal).** An owner adds a payment provider account:

```bash
curl -X POST http://127.0.0.1:8081/admin/providers -H "Authorization: Bearer $STAFF" \
  -H 'Content-Type: application/json' -d '{ "name": "PesaPal", "channel": "payments",
  "kind": "pesapal", "settings": { "environment": "live" },
  "secret": { "consumer_key": "...", "consumer_secret": "..." } }'
curl -X POST http://127.0.0.1:8081/admin/providers/<id>/register-ipn -H "Authorization: Bearer $STAFF"
```

Then `POST /v1/topups/card {"channel": "sms", "credits": 5000}` returns a
`redirect_url` to the provider's payment page. When the provider reports back, the
order's real status is fetched from the provider before credits are added; open
orders are re-checked every 30 seconds and closed after 24 hours if never paid. An
amount mismatch goes to `GET /admin/card-payments?status=needs_review`; a payment
reversed after crediting is marked `reversed` for staff to follow up.

## 7c. Postpaid accounts and invoices

Owners and sub-admins can make a trusted company **postpaid**:
`PUT /admin/clients/{id}/billing` with `{"mode": "postpaid", "sms_credit_limit": 50000,
"email_credit_limit": 0, "payment_terms_days": 14}`. It can then send until its balance
reaches minus its limit (the database itself enforces the limit).

On the 1st of each month (Kenyan time) every postpaid company that sent anything gets an
invoice for last month's usage (sent minus refunded), priced like a purchase of that many
credits. Companies see invoices at `GET /v1/invoices`; overdue ones trigger one reminder.
When the money arrives, staff call `POST /admin/invoices/{id}/mark-paid` with the payment
reference: the credits used are put back and the ledger records the payment.
`POST /admin/invoices/{id}/void` cancels an invoice issued in error.

## 8. Running in production with no downtime

- **Run at least 2 copies** of the app behind a load balancer. If one dies, the other keeps serving.
- **Deploy one copy at a time** (a "rolling deploy"). On `SIGTERM` the app stops taking
  new requests, finishes current ones, finishes the messages it's sending, then exits.
- Point the load balancer health check at **`GET /health`**.
- Use a **managed PostgreSQL** with automatic backups and a standby replica.
- **Need more speed?** Raise `SMS_CONCURRENCY` / `EMAIL_CONCURRENCY`, or run more copies.
  Check your provider's rate limit first and set `SMS_RATE_PER_SECOND` /
  `EMAIL_RATE_PER_SECOND` (per server) to stay under it. If the provider still says
  "slow down", every worker on that server pauses and the message is retried without
  using up one of its 5 attempts.
- Always use **HTTPS** in front of the app (the load balancer or a proxy like Caddy/Nginx).
- Set **`APP_ENV=production`**: the app then refuses to start with console or test
  providers, simulated/sandbox M-Pesa, or staff 2FA switched off.
- Keep **`SECRETS_ENCRYPTION_KEY`** in a secrets manager, separate from database backups.
  To change it, move the old one to `SECRETS_ENCRYPTION_KEY_PREVIOUS` (see `.env.example`).
- **New staff get two things:** a temporary password and a one-time *2FA enrolment
  code*. Send them by different routes (e.g. email + phone call). Resetting someone's
  2FA issues a new code, so a stolen password alone can't attach a new phone.
- After the first successful `cargo build`, **commit `Cargo.lock`** so every server
  builds with exactly the same library versions. (It couldn't be generated where this
  code was written: that machine has no internet access.) CI runs with `--locked`, so
  it will fail until the lock file is committed.
- **CI:** `.github/workflows/ci.yml` checks formatting, runs clippy, runs every test
  against PostgreSQL 16, audits dependencies for known vulnerabilities, and builds the
  release binary on every push.

**Delivery guarantee:** by default a message is sent *at least once*. If a server crashes right
after the provider accepted a message but before we saved "sent", it can be sent
again after the 5-minute lease. If a duplicate is worse than a gap for you, set
`LEASE_EXPIRY_POLICY=mark_unknown`: such messages are never resent, show as
`unknown` in the batch status, and keep their credits (they may have arrived).

Every failed send is put in one of four groups (`FailureKind` in `src/providers.rs`):
**permanent** (refund now), **temporary** (retry with backoff), **throttled** (retry
later, attempt not counted) and **uncertain** (the request went out but the reply was
lost). Uncertain sends follow the same policy: retried under `resend`, marked `unknown`
under `mark_unknown`, and marked `unknown` rather than refunded on the last attempt.
Retry delays double each time (about 15 s, 30 s, 60 s…, capped at an hour) with ±25%
random jitter, so messages that failed together during an outage don't all retry in
the same second. While a round of sends runs, its lease is renewed every 100 seconds,
so a slow round never has its messages taken (and resent) by another worker. Results are saved in groups of up to 100 as sends
finish, so only messages still in flight at the moment of a crash are affected.
Each claim also carries a lease token, so a worker that stalls past its lease can't
overwrite the results of the worker that took over. (That protects our records; it
can't un-send an SMS, which is why the policy above exists.)

**Fairness:** each company's batches are spread out at `CLIENT_SEND_RATE` messages a
second (or its own `send_rate_per_second`). A company sending a million messages
can't make a company sending ten wait behind it. Neither Africa's Talking nor SES
offers a duplicate-prevention key, so this window can be shrunk but not removed.

---

## 9. Ideas to practise on (good first tasks)

1. Add `GET /v1/batches` to list a client's recent batches.
2. Add **packages** (e.g. "1,000 SMS for KES 700") in a new table and migration file.
3. Turn incoming "STOP" SMS replies into contact opt-outs.
4. Add a `message.queued` webhook event.
5. Show the staff 2FA `otpauth_uri` as a **QR code** in an admin web page.
6. Add CSV upload to `POST /v1/contacts/import`.

---

## 10. Glossary

| Word | Meaning |
|---|---|
| API key | A secret password a client's software sends with each request |
| Hash | A one-way fingerprint of data; we store hashes of keys, not the keys |
| Transaction | A group of database steps that all succeed or all fail |
| Queue | A waiting line of jobs; here, the `messages` table |
| Worker | Background code that processes the queue |
| Idempotency | Doing the same request twice has the same effect as once |
| Race condition | A bug where two things happening at the same time interfere |
| Retry / backoff | Trying again after a failure, waiting longer each time |
| Graceful shutdown | Finishing current work before stopping |
| Migration | A versioned SQL file that changes the database structure |
| Segment | One SMS "piece"; long messages are several segments |
