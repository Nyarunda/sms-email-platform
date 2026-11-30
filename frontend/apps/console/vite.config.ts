/// <reference types="vitest/config" />
import { fileURLToPath, URL } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vite'

// The staff API listens on the private admin port (ADMIN_BIND_ADDRESS,
// 127.0.0.1:8081 by default). Serve this console only on that private network.
const api = process.env.STEMIC_ADMIN_API ?? 'http://127.0.0.1:8081'

export default defineConfig({
  plugins: [vue(), tailwindcss()],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  server: { port: 5174, proxy: { '/admin': { target: api, changeOrigin: false } } },
  build: { sourcemap: false, target: 'es2022' },
  test: { environment: 'jsdom' },
})
