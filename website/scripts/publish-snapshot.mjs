import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { extname, join, relative, resolve } from 'node:path';

const bucket = process.env.R2_SNAPSHOT_BUCKET || 'rogrid-docs-snapshots';
const rootDir = resolve(import.meta.dirname, '..');
const wranglerBin = resolve(rootDir, 'node_modules', 'wrangler', 'bin', 'wrangler.js');

const deleteIdx = process.argv.indexOf('--delete-pointer');
if (deleteIdx !== -1) {
  const target = process.argv[deleteIdx + 1]?.trim();
  if (!target || !/^(next|v\d+\.\d+)$/.test(target)) {
    console.error(`Invalid pointer target "${target || ''}" for --delete-pointer.`);
    process.exit(1);
  }
  execFileSync(
    process.execPath,
    [wranglerBin, 'r2', 'object', 'delete', `${bucket}/pointers/${target}`, '--remote'],
    { cwd: rootDir, stdio: 'inherit' },
  );
  console.log(`Cleared pointer pointers/${target}.`);
  process.exit(0);
}

const version = process.env.DOCS_VERSION?.trim();
const sha = (process.env.GITHUB_SHA || 'manual').slice(0, 12);

if (!version || !/^(next|v\d+\.\d+)$/.test(version)) {
  console.error(
    `Invalid DOCS_VERSION "${version || ''}". Expected "next" or "v<major>.<minor>" (e.g. v0.8).`,
  );
  process.exit(1);
}

const sourceDir = resolve(rootDir, 'dist', 'docs', version);
if (!existsSync(sourceDir)) {
  console.error(`Built snapshot directory not found: ${sourceDir}`);
  process.exit(1);
}

const MIME = {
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

function walk(dir, files = []) {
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

function putObject(key, filePath, contentType) {
  execFileSync(
    process.execPath,
    [
      wranglerBin,
      'r2',
      'object',
      'put',
      `${bucket}/${key}`,
      '--file',
      filePath,
      '--content-type',
      contentType,
      '--remote',
    ],
    {
      cwd: rootDir,
      stdio: 'inherit',
    },
  );
}

const files = walk(sourceDir);
console.log(`Uploading ${files.length} files to r2://${bucket}/snapshots/${version}/${sha}/ ...`);

for (const filePath of files) {
  const rel = relative(sourceDir, filePath).replace(/\\/g, '/');
  const contentType = MIME[extname(filePath).toLowerCase()] || 'application/octet-stream';
  putObject(`snapshots/${version}/${sha}/${rel}`, filePath, contentType);
}

const pointerFile = join(tmpdir(), `rogrid-pointer-${version}-${sha}.txt`);
writeFileSync(pointerFile, sha, 'utf8');
putObject(`pointers/${version}`, pointerFile, 'text/plain; charset=utf-8');

console.log(`Snapshot ${version} atomically updated to ${sha}.`);
