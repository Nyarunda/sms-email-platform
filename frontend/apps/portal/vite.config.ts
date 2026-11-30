/// <reference types="vitest/config" />
import { fileURLToPath, URL } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vite'

// In development the API runs separately (cargo run): requests to /v1 are
// forwarded to it, so the browser sees one origin, as in production behind
// the reverse proxy. Set STEMIC_API to point elsewhere.
// 127.0.0.1, not localhost: Node may resolve localhost to IPv6 (::1) while the
// API listens on IPv4 (0.0.0.0:8080), and every request would fail.
const api = process.env.STEMIC_API ?? 'http://127.0.0.1:8080'

export default defineConfig({
  plugins: [vue(), tailwindcss()],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  server: { port: 5173, proxy: { '/v1': { target: api, changeOrigin: false } } },
  build: { sourcemap: false, target: 'es2022' },
  test: { environment: 'jsdom' },
})
