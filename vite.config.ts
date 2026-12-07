import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

const TDARR_TARGET = process.env.TDARR_SERVER_URL || 'http://127.0.0.1:8266';

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    host: '0.0.0.0',
    port: Number(process.env.PORT || 8267),
    proxy: {
      '/api': {
        target: TDARR_TARGET,
        changeOrigin: true,
      },
    },
  },
});
