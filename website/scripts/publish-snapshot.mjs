import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { extname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

export const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
  '.md': 'text/markdown; charset=utf-8',
  '.xml': 'application/xml; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.webp': 'image/webp',
  '.avif': 'image/avif',
  '.ico': 'image/x-icon',
  '.woff2': 'font/woff2',
  '.wasm': 'application/wasm',
  '.pf_fragment': 'application/octet-stream',
  '.pf_index': 'application/octet-stream',
  '.pf_meta': 'application/octet-stream',
  '.pagefind': 'application/octet-stream',
};

const RETRYABLE_STATUSES = new Set([408, 429]);

export function encodeObjectKey(key) {
  return key
    .split('/')
    .map((segment) => encodeURIComponent(segment))
    .join('/');
}

export function walk(dir, files = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      walk(full, files);
    } else {
      files.push(full);
    }
  }
  return files;
}

function isRetryableStatus(status) {
  return status >= 500 || RETRYABLE_STATUSES.has(status);
}

function retryDelayMs(res, attempt, baseDelayMs) {
  const retryAfter = res?.headers?.get('retry-after');
  if (retryAfter) {
    const seconds = Number(retryAfter);
    if (Number.isFinite(seconds) && seconds >= 0 && seconds <= 30) {
      return Math.ceil(seconds * 1000);
    }
  }
  return baseDelayMs * 2 ** (attempt - 1);
}

function sleep(ms) {
  return new Promise((resolvePromise) => setTimeout(resolvePromise, ms));
}

export function createR2Client({
  accountId,
  apiToken,
  bucket,
  apiBase = process.env.R2_API_BASE_URL || 'https://api.cloudflare.com/client/v4',
  maxAttempts = 4,
  baseDelayMs = 250,
  timeoutMs = 30_000,
  fetchImpl = globalThis.fetch,
}) {
  if (!accountId || !apiToken) {
    throw new Error(
      'Missing CLOUDFLARE_ACCOUNT_ID or CLOUDFLARE_API_TOKEN environment variable.',
    );
  }

  const base = apiBase.replace(/\/$/, '');
  const bucketUrl = `${base}/accounts/${encodeURIComponent(accountId)}/r2/buckets/${encodeURIComponent(bucket)}/objects`;

  async function requestWithRetry(method, key, { body, contentType, acceptNotFound = false } = {}) {
    const url = `${bucketUrl}/${encodeObjectKey(key)}`;
    const headers = {
      Authorization: `Bearer ${apiToken}`,
    };
    if (contentType) {
      headers['Content-Type'] = contentType;
    }

    let lastError;
    for (let attempt = 1; attempt <= maxAttempts; attempt++) {
      try {
        const res = await fetchImpl(url, {
          method,
          headers,
          body,
          signal: AbortSignal.timeout(timeoutMs),
        });

        if (res.ok || (acceptNotFound && res.status === 404)) {
          await res.arrayBuffer().catch(() => {});
          return;
        }

        const detail = (await res.text().catch(() => '')).slice(0, 400);
        const err = new Error(
          `R2 ${method} "${key}" failed (${res.status} ${res.statusText})${detail ? `: ${detail}` : ''}`,
        );

        if (attempt < maxAttempts && isRetryableStatus(res.status)) {
          lastError = err;
          await sleep(retryDelayMs(res, attempt, baseDelayMs));
          continue;
        }
        throw err;
      } catch (err) {
        if (err?.message?.startsWith(`R2 ${method} "`)) {
          throw err;
        }
        lastError = err;
        if (attempt < maxAttempts) {
          await sleep(baseDelayMs * 2 ** (attempt - 1));
          continue;
        }
        throw new Error(
          `R2 ${method} "${key}" failed after ${maxAttempts} attempts: ${err?.message || err}`,
        );
      }
    }
    throw lastError;
  }

  return {
    putObject(key, body, contentType) {
      return requestWithRetry('PUT', key, { body, contentType });
    },
    deleteObject(key) {
      return requestWithRetry('DELETE', key, { acceptNotFound: true });
    },
  };
}

export async function runPool(items, concurrency, worker) {
  const limit = Math.max(1, Math.min(concurrency, items.length || 1));
  let index = 0;
  let aborted = false;

  async function runWorker() {
    while (!aborted) {
      const current = index++;
      if (current >= items.length) return;
      try {
        await worker(items[current], current);
      } catch (err) {
        aborted = true;
        throw err;
      }
    }
  }

  await Promise.all(Array.from({ length: limit }, () => runWorker()));
}

export async function deletePointer({ client, target }) {
  if (!target || !/^(next|v\d+\.\d+)$/.test(target)) {
    throw new Error(`Invalid pointer target "${target || ''}" for --delete-pointer.`);
  }
  await client.deleteObject(`pointers/${target}`);
}

export async function publishSnapshot({
  client,
  sourceDir,
  version,
  sha,
  concurrency = 12,
}) {
  if (!version || !/^(next|v\d+\.\d+)$/.test(version)) {
    throw new Error(
      `Invalid DOCS_VERSION "${version || ''}". Expected "next" or "v<major>.<minor>" (e.g. v0.8).`,
    );
  }
  if (!existsSync(sourceDir)) {
    throw new Error(`Built snapshot directory not found: ${sourceDir}`);
  }

  const files = walk(sourceDir);
  await runPool(files, concurrency, async (filePath) => {
    const rel = relative(sourceDir, filePath).replace(/\\/g, '/');
    const contentType = MIME[extname(filePath).toLowerCase()] || 'application/octet-stream';
    const body = readFileSync(filePath);
    await client.putObject(`snapshots/${version}/${sha}/${rel}`, body, contentType);
  });

  await client.putObject(
    `pointers/${version}`,
    Buffer.from(sha, 'utf8'),
    'text/plain; charset=utf-8',
  );

  return files.length;
}

async function main() {
  const bucket = process.env.R2_SNAPSHOT_BUCKET || 'rogrid-docs-snapshots';
  const rootDir = resolve(import.meta.dirname, '..');
  const parsedConcurrency = Number(process.env.R2_UPLOAD_CONCURRENCY || '12');
  const concurrency =
    Number.isInteger(parsedConcurrency) && parsedConcurrency > 0 ? parsedConcurrency : 12;

  const client = createR2Client({
    accountId: process.env.CLOUDFLARE_ACCOUNT_ID?.trim(),
    apiToken: process.env.CLOUDFLARE_API_TOKEN?.trim(),
    bucket,
  });

  const deleteIdx = process.argv.indexOf('--delete-pointer');
  if (deleteIdx !== -1) {
    const target = process.argv[deleteIdx + 1]?.trim();
    await deletePointer({ client, target });
    console.log(`Cleared pointer pointers/${target}.`);
    return;
  }

  const version = process.env.DOCS_VERSION?.trim();
  const sha = (process.env.GITHUB_SHA || 'manual').slice(0, 12);
  const sourceDir = resolve(rootDir, 'dist', 'docs', version || '');

  const startedAt = Date.now();
  const count = await publishSnapshot({
    client,
    sourceDir,
    version,
    sha,
    concurrency,
  });
  const elapsedSec = ((Date.now() - startedAt) / 1000).toFixed(2);
  console.log(
    `Uploaded ${count} files to r2://${bucket}/snapshots/${version}/${sha}/ in ${elapsedSec}s.`,
  );
  console.log(`Snapshot ${version} atomically updated to ${sha}.`);
}

const isEntrypoint =
  process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isEntrypoint) {
  main().catch((err) => {
    console.error(err?.message || err);
    process.exit(1);
  });
}
