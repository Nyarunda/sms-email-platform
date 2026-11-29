// =============================================================================
// HTTP load test for the full app (run against STAGING, never production).
//
// What it does: many companies send bulk SMS at a steady rate, and we check
// that requests are accepted quickly and almost never fail.
//
// Install k6:  https://k6.io/docs/get-started/installation/
// Run:
//   BASE_URL=https://staging.example.com \
//   API_KEYS=sk_aaa,sk_bbb,sk_ccc \
//   RATE=50 RECIPIENTS=100 DURATION=2m \
//   k6 run loadtest/send-sms.js
//
// Before you start, on the staging server:
//   * SMS_PROVIDER=console (or Africa's Talking SANDBOX) so nothing is really sent
//   * give each test company plenty of credits
//   * use several API keys (several companies): each company is rate limited
//     to RATE_LIMIT_PER_SECOND, so one key alone will hit 429s by design
//
// Messages per minute = RATE x RECIPIENTS x 60
//   (RATE=50, RECIPIENTS=100 -> 300,000 messages a minute)
// =============================================================================

import http from 'k6/http';
import { check } from 'k6';

const BASE = __ENV.BASE_URL || 'http://localhost:8080';
const KEYS = (__ENV.API_KEYS || '').split(',').filter(Boolean);
const RATE = parseInt(__ENV.RATE || '20', 10);           // requests per second
const RECIPIENTS = parseInt(__ENV.RECIPIENTS || '100', 10); // recipients per request

if (KEYS.length === 0) {
  throw new Error('Set API_KEYS to one or more comma-separated sk_ keys');
}

export const options = {
  scenarios: {
    bulk_sends: {
      executor: 'constant-arrival-rate', // a steady rate, however slow the server gets
      rate: RATE,
      timeUnit: '1s',
      duration: __ENV.DURATION || '2m',
      preAllocatedVUs: 50,
      maxVUs: 500,
    },
  },
  // The test FAILS if these aren't met — use it as a release gate.
  thresholds: {
    http_req_failed: ['rate<0.01'],   // under 1% errors
    http_req_duration: ['p(95)<500'], // 95% of requests answered within 500 ms
  },
};

function randomKenyanNumber() {
  const digits = String(Math.floor(Math.random() * 1e8)).padStart(8, '0');
  return `+2547${digits}`;
}

export default function () {
  const key = KEYS[Math.floor(Math.random() * KEYS.length)];
  const to = Array.from({ length: RECIPIENTS }, randomKenyanNumber);

  const res = http.post(
    `${BASE}/v1/sms`,
    JSON.stringify({ to, message: 'Load test message' }),
    { headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${key}` } },
  );

  check(res, {
    'accepted (202)': (r) => r.status === 202,
    'not rate limited': (r) => r.status !== 429,
    'credits available': (r) => r.status !== 402,
  });
}
