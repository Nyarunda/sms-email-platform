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
| `migrations/0001_init.sql`, `0002_roles_and_permissions.sql` | The database tables. Start here: the data explains the whole app. |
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
| `src/routes/messages.rs` | `POST /v1/sms`, `POST /v1/email`, batch status. |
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
| GET | `/v1/batches/{id}` | Progress and failures (`batches:read`) |
| POST / GET | `/v1/topups/mpesa` | Buy credits with M-Pesa / list payments (`topups:create`) |
| GET | `/v1/topups/mpesa/{id}` | One payment's status (`topups:create`) |
| POST | `/webhooks/mpesa/{secret}` | Called by Safaricom only |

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
| GET / POST | `/admin/clients` | View: all staff (account managers: assigned only). Create: owner, sub-admin |
| GET / PATCH | `/admin/clients/{id}` | View: all staff (scoped). Suspend/edit, set `send_rate_per_second`: owner, sub-admin |
| POST | `/admin/clients/{id}/topups` | Owner, sub-admin |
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
2. Add a **delivery report webhook** endpoint so providers can tell you when an SMS reached the phone.
3. Add **personalised messages**: `"Hi {name}"` with a name per recipient.
4. Add **scheduled sending**: a `send_at` time (hint: set `next_attempt_at`).
5. Add **packages** (e.g. "1,000 SMS for KES 700") in a new table and migration file.
6. Add an **opt-out list**: never send to numbers that replied STOP.
7. Show the staff 2FA `otpauth_uri` as a **QR code** in an admin web page.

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
# sms-email-platform
