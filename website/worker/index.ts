import {
  type VersionsManifest,
  resolveRoute,
} from './router';

interface Env {
  ASSETS: Fetcher;
  DOCS_SNAPSHOTS?: R2Bucket;
  DOCS_MEDIA?: R2Bucket;
}

const MIME_BY_EXT: Record<string, string> = {
  html: 'text/html; charset=utf-8',
  css: 'text/css; charset=utf-8',
  js: 'text/javascript; charset=utf-8',
  mjs: 'text/javascript; charset=utf-8',
  json: 'application/json; charset=utf-8',
  txt: 'text/plain; charset=utf-8',
  md: 'text/markdown; charset=utf-8',
  xml: 'application/xml; charset=utf-8',
  svg: 'image/svg+xml',
  png: 'image/png',
  webp: 'image/webp',
  avif: 'image/avif',
  ico: 'image/x-icon',
  woff2: 'font/woff2',
  wasm: 'application/wasm',
  mp4: 'video/mp4',
  webm: 'video/webm',
};

const FALLBACK_MANIFEST: VersionsManifest = {
  latest: 'v0.6',
  prerelease: null,
  versions: [{ id: 'v0.6', label: 'v0.6 (Latest)', path: '/docs/', status: 'latest' }],
};

function guessContentType(key: string): string {
  const dot = key.lastIndexOf('.');
  if (dot === -1) return 'application/octet-stream';
  return MIME_BY_EXT[key.slice(dot + 1).toLowerCase()] || 'application/octet-stream';
}

async function loadManifest(env: Env, origin: string): Promise<VersionsManifest> {
  try {
    const res = await env.ASSETS.fetch(new Request(`${origin}/versions.json`));
    if (res.ok) {
      return (await res.json()) as VersionsManifest;
    }
  } catch {
    // Fall back to default manifest.
  }
  return FALLBACK_MANIFEST;
}

function withVaryAccept(response: Response): Response {
  const headers = new Headers(response.headers);
  const existing = headers.get('Vary');
  if (!existing) {
    headers.set('Vary', 'Accept');
  } else if (!existing.toLowerCase().includes('accept')) {
    headers.set('Vary', `${existing}, Accept`);
  }
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

async function serveSnapshot(
  bucket: R2Bucket | undefined,
  version: string,
  relPath: string,
  wantsMarkdown: boolean,
  origin: string,
): Promise<Response> {
  const fallbackNextRedirect = () =>
    Response.redirect(`${origin}/docs/${relPath.replace(/^\/+/, '')}`, 302);

  if (!bucket) {
    if (version === 'next') return fallbackNextRedirect();
    return new Response('Version snapshot storage is not configured.', { status: 404 });
  }

  const pointerObj = await bucket.get(`pointers/${version}`);
  if (!pointerObj) {
    if (version === 'next') return fallbackNextRedirect();
    return new Response(`Documentation version "${version}" not found.`, { status: 404 });
  }
  const sha = (await pointerObj.text()).trim();
  if (!sha || !/^[a-z0-9._-]+$/i.test(sha)) {
    return new Response('Invalid snapshot pointer.', { status: 500 });
  }

  const cleanRel = relPath.replace(/^\/+|\/+$/g, '');
  const hasExt = /\.[a-z0-9]+$/i.test(cleanRel);
  const candidates: string[] = [];

  if (wantsMarkdown && !hasExt) {
    candidates.push(cleanRel === '' ? 'index.md' : `${cleanRel}.md`);
  }
  if (cleanRel === '') {
    candidates.push('index.html');
  } else if (hasExt) {
    candidates.push(cleanRel);
  } else {
    candidates.push(`${cleanRel}/index.html`, `${cleanRel}.html`);
  }

  for (const candidate of candidates) {
    const key = `snapshots/${version}/${sha}/${candidate}`;
    const obj = await bucket.get(key);
    if (!obj) continue;

    const headers = new Headers();
    obj.writeHttpMetadata(headers);
    if (!headers.has('Content-Type')) {
      headers.set('Content-Type', guessContentType(candidate));
    }
    headers.set('X-Robots-Tag', 'noindex, follow');
    headers.set('ETag', obj.httpEtag);

    const isHashedAsset = candidate.startsWith('_astro/') || candidate.startsWith('pagefind/');
    headers.set(
      'Cache-Control',
      isHashedAsset
        ? 'public, max-age=31536000, immutable'
        : 'public, max-age=300, stale-while-revalidate=600',
    );
    if (!hasExt) {
      headers.set('Vary', 'Accept');
    }

    return new Response(obj.body, { headers });
  }

  return new Response('Page not found in this documentation version.', {
    status: 404,
    headers: { 'X-Robots-Tag': 'noindex, follow' },
  });
}

async function serveMedia(bucket: R2Bucket | undefined, key: string): Promise<Response> {
  if (!bucket) {
    return new Response('Media bucket is not configured.', { status: 404 });
  }
  const obj = await bucket.get(key);
  if (!obj) {
    return new Response('Media not found.', { status: 404 });
  }
  const headers = new Headers();
  obj.writeHttpMetadata(headers);
  if (!headers.has('Content-Type')) {
    headers.set('Content-Type', guessContentType(key));
  }
  headers.set('Cache-Control', 'public, max-age=31536000, immutable');
  headers.set('ETag', obj.httpEtag);
  return new Response(obj.body, { headers });
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      return new Response('Method Not Allowed', { status: 405 });
    }

    const url = new URL(request.url);
    const manifest = await loadManifest(env, url.origin);
    const decision = resolveRoute(url.pathname, request.headers.get('Accept'), manifest);

    switch (decision.kind) {
      case 'bad_request':
        return new Response('Bad Request', { status: 400 });

      case 'redirect':
        return Response.redirect(`${url.origin}${decision.location}${url.search}`, decision.status);

      case 'media':
        return serveMedia(env.DOCS_MEDIA, decision.key);

      case 'snapshot':
        return serveSnapshot(
          env.DOCS_SNAPSHOTS,
          decision.version,
          decision.relPath,
          decision.wantsMarkdown,
          url.origin,
        );

      case 'asset': {
        const targetUrl = new URL(url.toString());
        targetUrl.pathname = decision.pathname;
        let res = await env.ASSETS.fetch(new Request(targetUrl, request));

        if (res.status === 404 && decision.markdownFallback) {
          const fallbackUrl = new URL(url.toString());
          fallbackUrl.pathname = decision.markdownFallback;
          res = await env.ASSETS.fetch(new Request(fallbackUrl, request));
        }

        return decision.varyAccept ? withVaryAccept(res) : res;
      }
    }
  },
};
