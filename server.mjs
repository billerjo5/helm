import http from 'node:http';
import https from 'node:https';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DIST_DIR = path.join(__dirname, 'dist');
const PORT = Number(process.env.PORT || 8267);
const HOST = process.env.HOST || '0.0.0.0';
const TDARR_SERVER_URL = (process.env.TDARR_SERVER_URL || 'http://127.0.0.1:8266').replace(/\/+$/, '');
const TDARR_API_KEY = process.env.TDARR_API_KEY || '';
const STOCK_UI_PORT = process.env.TDARR_STOCK_UI_PORT || '8265';

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.txt': 'text/plain; charset=utf-8',
};

function proxyToTdarr(req, res) {
  const targetUrl = new URL(req.url, TDARR_SERVER_URL);
  const transport = targetUrl.protocol === 'https:' ? https : http;

  const headers = { ...req.headers };
  delete headers.host;
  delete headers.connection;
  if (TDARR_API_KEY && !headers['x-api-key'] && !headers.authorization) {
    headers['x-api-key'] = TDARR_API_KEY;
  }

  const proxyReq = transport.request(
    {
      hostname: targetUrl.hostname,
      port: targetUrl.port || (targetUrl.protocol === 'https:' ? 443 : 80),
      path: targetUrl.pathname + targetUrl.search,
      method: req.method,
      headers,
    },
    (proxyRes) => {
      res.writeHead(proxyRes.statusCode || 502, proxyRes.headers);
      proxyRes.pipe(res, { end: true });
    },
  );

  proxyReq.on('error', (err) => {
    if (!res.headersSent) {
      res.writeHead(502, { 'Content-Type': 'application/json' });
    }
    res.end(
      JSON.stringify({
        error: 'Bad Gateway',
        message: `Could not reach Tdarr server at ${TDARR_SERVER_URL}: ${err.message}`,
      }),
    );
  });

  req.pipe(proxyReq, { end: true });
}

function serveStatic(req, res) {
  const urlPath = (req.url || '/').split('?')[0];

  if (urlPath === '/health') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ ok: true, target: TDARR_SERVER_URL, stockUiPort: STOCK_UI_PORT }));
    return;
  }

  if (urlPath === '/helm-config.json' || urlPath === '/deck-config.json') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(
      JSON.stringify({
        tdarrServerUrl: TDARR_SERVER_URL,
        stockUiPort: STOCK_UI_PORT,
      }),
    );
    return;
  }

  const relPath = urlPath.replace(/^\/+/, '');
  const normalized = path.normalize(relPath).replace(/^(\.\.[/\\])+/, '');
  let filePath = path.join(DIST_DIR, !normalized || normalized === '.' ? 'index.html' : normalized);

  if (!filePath.startsWith(DIST_DIR)) {
    res.writeHead(403);
    res.end('Forbidden');
    return;
  }

  if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
    filePath = path.join(DIST_DIR, 'index.html');
  }

  if (!fs.existsSync(filePath)) {
    res.writeHead(503, { 'Content-Type': 'text/plain' });
    res.end('Frontend build not found. Run `npm run build` first.');
    return;
  }

  const ext = path.extname(filePath).toLowerCase();
  const isAsset = urlPath.startsWith('/assets/');
  res.writeHead(200, {
    'Content-Type': MIME[ext] || 'application/octet-stream',
    'Cache-Control': isAsset ? 'public, max-age=31536000, immutable' : 'no-cache',
  });
  fs.createReadStream(filePath).pipe(res);
}

const server = http.createServer((req, res) => {
  if ((req.url || '').startsWith('/api/')) {
    proxyToTdarr(req, res);
    return;
  }
  serveStatic(req, res);
});

server.listen(PORT, HOST, () => {
  console.log(`[tdarr-helm] Listening on http://${HOST}:${PORT}`);
  console.log(`[tdarr-helm] Proxying /api/* -> ${TDARR_SERVER_URL}`);
});
