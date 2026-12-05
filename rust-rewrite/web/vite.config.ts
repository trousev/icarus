import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    // Порт фиксирован: script/server печатает ссылку и проверяет его до запуска.
    port: 5173,
    strictPort: true,
    // В разработке панель живёт на Vite, API — на Rust.
    proxy: { '/api': 'http://127.0.0.1:8080' },
  },
});
