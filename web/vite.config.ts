import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import fs from 'node:fs';
import path from 'node:path';

const pkg = JSON.parse(fs.readFileSync(path.resolve(__dirname, 'package.json'), 'utf8'));
const webVersion = process.env.VITE_HELM_VERSION || pkg.version || '0.1.0';

function emitVersionJsonPlugin() {
  return {
    name: 'helm-emit-version-json',
    generateBundle(this: { emitFile: (file: { type: 'asset'; fileName: string; source: string }) => void }) {
      this.emitFile({
        type: 'asset',
        fileName: 'version.json',
        source: JSON.stringify({ version: webVersion }, null, 2) + '\n',
      });
    },
  };
}

export default defineConfig({
  base: './',
  define: {
    __HELM_WEB_VERSION__: JSON.stringify(webVersion),
  },
  plugins: [react(), tailwindcss(), emitVersionJsonPlugin()],
  server: {
    host: '0.0.0.0',
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8484',
        changeOrigin: true,
        ws: true,
      },
      '/health': {
        target: 'http://127.0.0.1:8484',
        changeOrigin: true,
      },
    },
  },
});
