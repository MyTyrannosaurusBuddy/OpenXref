import { defineConfig } from 'vite'

export default defineConfig({
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://127.0.0.1:7890',
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: false,
  },
})
