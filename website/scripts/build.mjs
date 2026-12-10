import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { buildBaseManifest, readCargoMinorVersion } from './docs-version.mjs';

const rootDir = resolve(import.meta.dirname, '..');
const distDir = resolve(rootDir, 'dist');
const docsBase = normalizeBase(process.env.DOCS_BASE);
const isLatestBuild = docsBase === '/docs';

function normalizeBase(raw) {
  const trimmed = (raw || '/docs').trim().replace(/\/+$/, '');
  return trimmed.startsWith('/') ? trimmed : `/${trimmed}`;
}

if (existsSync(distDir)) {
  rmSync(distDir, { recursive: true, force: true });
}

const astroBin = resolve(rootDir, 'node_modules', 'astro', 'bin', 'astro.mjs');

execFileSync(process.execPath, [astroBin, 'build'], {
  cwd: rootDir,
  stdio: 'inherit',
  env: {
    ...process.env,
    DOCS_BASE: docsBase,
  },
});

if (isLatestBuild) {
  mkdirSync(distDir, { recursive: true });
  copyFileSync(resolve(rootDir, 'static-root', 'index.html'), resolve(distDir, 'index.html'));
  copyFileSync(resolve(rootDir, 'static-root', 'robots.txt'), resolve(distDir, 'robots.txt'));

  const latestVersion = (process.env.DOCS_VERSION || readCargoMinorVersion()).trim();
  const manifest = buildBaseManifest(latestVersion);
  writeFileSync(resolve(distDir, 'versions.json'), `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  const docsOutDir = resolve(distDir, 'docs');
  const docsLlms = readFileSync(resolve(docsOutDir, 'llms.txt'), 'utf8').trimEnd();
  writeFileSync(resolve(distDir, 'llms.txt'), `${docsLlms}\n`, 'utf8');
  copyFileSync(resolve(docsOutDir, 'llms-full.txt'), resolve(distDir, 'llms-full.txt'));
}
