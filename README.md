# Stemic messaging platform

Sell and send SMS, email, WhatsApp, USSD and surveys, with prepaid credits,
M-Pesa and card top-ups, bulk sending and a full API.

| Folder | What | Start here |
|---|---|---|
| [`backend/`](backend/) | Rust API, workers, SMPP and SMTP servers (Axum, Tokio, PostgreSQL) | [`backend/README.md`](backend/README.md) |
| [`frontend/`](frontend/) | Vue 3 customer portal and staff console | [`frontend/README.md`](frontend/README.md) |
| `docker-compose.yml` | PostgreSQL for development and tests | `docker compose up -d` |

## Quick start

```bash
docker compose up -d                 # PostgreSQL on localhost:15432
cd backend
cp .env.example .env                 # then fill in the values
cargo run                            # API on :8080, staff API on 127.0.0.1:8081
cargo test --locked --all-targets    # every test (needs the database)
```

CI (`.github/workflows/ci.yml`) checks formatting, lints, runs every test against
PostgreSQL 16, audits dependencies and builds the release binary on every push.
