import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    // The port is fixed: script/server prints the link and checks it before starting.
    port: 5173,
    strictPort: true,
    // In development the panel lives on Vite, the API on Rust.
    proxy: { '/api': 'http://127.0.0.1:8080' },
  },
});
