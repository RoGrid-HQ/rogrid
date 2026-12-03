import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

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
  copyFileSync(resolve(rootDir, 'versions.json'), resolve(distDir, 'versions.json'));

  const docsOutDir = resolve(distDir, 'docs');
  const docsLlms = readFileSync(resolve(docsOutDir, 'llms.txt'), 'utf8').trimEnd();
  const manifest = JSON.parse(readFileSync(resolve(rootDir, 'versions.json'), 'utf8'));

  const extraVersionLines = [];
  if (manifest.prerelease?.path) {
    const p = manifest.prerelease.path.replace(/\/+$/, '');
    extraVersionLines.push(
      `- [${manifest.prerelease.label} (pre-release)](https://rogrid.dev${p}/llms.txt)`,
    );
  }
  for (const v of manifest.versions || []) {
    if (v.status === 'legacy') {
      const p = v.path.replace(/\/+$/, '');
      extraVersionLines.push(`- [${v.label} (legacy)](https://rogrid.dev${p}/llms.txt)`);
    }
  }

  let rootLlms = docsLlms;
  if (extraVersionLines.length > 0) {
    rootLlms += `\n\n## Other Versions\n\n${extraVersionLines.join('\n')}`;
  }
  rootLlms += '\n';

  writeFileSync(resolve(distDir, 'llms.txt'), rootLlms, 'utf8');
  copyFileSync(resolve(docsOutDir, 'llms-full.txt'), resolve(distDir, 'llms-full.txt'));
}
