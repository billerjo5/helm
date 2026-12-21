declare global {
  interface Window {
    __HELM_BASE_PATH__?: string;
    __HELM_WEB_VERSION__?: string;
  }
}

declare const __HELM_WEB_VERSION__: string | undefined;

export function normalizeBasePath(raw?: string | null): string {
  const trimmed = (raw ?? '').trim();
  if (!trimmed || trimmed === '/') return '';
  const cleaned = trimmed.replace(/\/+$/, '');
  return cleaned.startsWith('/') ? cleaned : `/${cleaned}`;
}

export function joinBasePath(basePath: string, path: string): string {
  const base = normalizeBasePath(basePath);
  const rel = path.startsWith('/') ? path : `/${path}`;
  return base ? `${base}${rel}` : rel;
}

export function getBasePath(): string {
  if (typeof window === 'undefined') return '';
  return normalizeBasePath(window.__HELM_BASE_PATH__);
}

export function apiUrl(path: string): string {
  return joinBasePath(getBasePath(), path);
}

export function getWebAppVersion(): string {
  if (typeof window !== 'undefined' && window.__HELM_WEB_VERSION__) {
    return window.__HELM_WEB_VERSION__.trim();
  }
  if (typeof __HELM_WEB_VERSION__ !== 'undefined' && __HELM_WEB_VERSION__) {
    return __HELM_WEB_VERSION__;
  }
  return '0.1.0';
}

export function isVersionMismatch(serverVersion?: string | null, webVersion?: string | null): boolean {
  const srv = (serverVersion ?? '').trim().replace(/^v/i, '');
  const web = (webVersion ?? '').trim().replace(/^v/i, '');
  if (!srv || !web) return false;
  return srv !== web;
}
