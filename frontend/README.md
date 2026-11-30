# Stemic frontend

Vue 3 + TypeScript + Vite + Tailwind CSS v4, styled like the
[Studio Admin](https://studio-admin.arhamkhnz.com) template (shadcn/ui look,
rebuilt for Vue with [reka-ui](https://reka-ui.com) primitives).

| Folder | What | Served |
|---|---|---|
| `apps/portal` | Customer portal: everything a company does | Public, e.g. `app.stemic.co.ke` |
| `apps/console` | Staff console | **Private network only**, next to the admin API |
| `packages/ui` | Shared components, theme, API client, formatting | Used by both apps |

## Run it

```bash
cd frontend
npm install
npm run dev:portal     # http://localhost:5173, forwards /v1 to the API on :8080
npm run dev:console    # http://localhost:5174, forwards /admin to 127.0.0.1:8081
```

Start the backend first (`cd backend && cargo run`). Point elsewhere with
`STEMIC_API=https://staging.example npm run dev:portal`.

## Check it

```bash
npm run typecheck      # vue-tsc on every package
npm test               # vitest
npm run build          # production builds in apps/*/dist
```

CI runs all three on every push.

## Deploying

Each app builds to static files (`apps/portal/dist`, `apps/console/dist`).
Serve them from the **same origin as their API**: a reverse proxy sends `/v1/*`
(portal) or `/admin/*` (console) to the backend and everything else to the
files, with `index.html` as the fallback for client-side routes. Same origin
means no CORS and the session token never leaves the site.

- The portal handles `/verify-email?token=...`, the link in sign-up emails
  (`PUBLIC_BASE_URL` must be the portal's address).
- Serve the console only where the admin API is reachable: never on the
  public internet.
- Recommended headers: `Content-Security-Policy: default-src 'self'; img-src
  'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`.

## Conventions

- Pages never put API data into HTML (`v-html` is not used); Vue escapes text.
- Session tokens live in `sessionStorage`: they disappear when the tab closes.
- Each page loads with `useResource()` and reports errors with `run()` (toasts).
- Navigation and routes are hidden and guarded by the signed-in person's
  permissions; the API checks every request again regardless.
