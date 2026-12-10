import { readdirSync, statSync } from 'node:fs';
import { extname, join, relative, resolve } from 'node:path';

const docsDir = resolve(import.meta.dirname, '..', 'src', 'content', 'docs');
const MAX_IMAGE_BYTES = 250 * 1024;
const FORBIDDEN_MEDIA_EXTS = new Set(['.gif', '.mp4', '.mov', '.webm', '.avi', '.mkv']);
const IMAGE_EXTS = new Set(['.png', '.jpg', '.jpeg', '.webp', '.avif', '.svg']);

const errors = [];

function walk(dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      walk(full);
      continue;
    }
    const ext = extname(entry.name).toLowerCase();
    const rel = relative(docsDir, full).replace(/\\/g, '/');

    if (FORBIDDEN_MEDIA_EXTS.has(ext)) {
      errors.push(
        `website/src/content/docs/${rel}: video/GIF files must not be committed to git — upload to Cloudflare R2 (/media/...) instead.`,
      );
      continue;
    }

    if (IMAGE_EXTS.has(ext)) {
      const size = statSync(full).size;
      if (size > MAX_IMAGE_BYTES) {
        const kb = (size / 1024).toFixed(1);
        errors.push(
          `website/src/content/docs/${rel}: image is ${kb} KB (limit: 250 KB). Convert to compressed .webp or host in Cloudflare R2.`,
        );
      }
    }
  }
}

walk(docsDir);

if (errors.length > 0) {
  console.error('Media check failed:');
  for (const err of errors) {
    console.error(`  - ${err}`);
  }
  process.exit(1);
}

console.log('Media check passed.');
