import test from 'node:test';
import assert from 'node:assert/strict';
import { buildDynamicManifest, resolveRoute } from './router.ts';

const manifest = {
  latest: 'v0.7',
  prerelease: null,
  versions: [
    { id: 'v0.7', label: 'v0.7 (Latest)', path: '/docs/', status: 'latest' },
    { id: 'v0.6', label: 'v0.6', path: '/docs/v0.6/', status: 'legacy' },
  ],
};

test('serves latest docs HTML by default', () => {
  const r = resolveRoute('/docs/core/endpoints/', 'text/html', manifest);
  assert.deepEqual(r, {
    kind: 'asset',
    pathname: '/docs/core/endpoints/',
    varyAccept: true,
  });
});

test('serves Markdown twin for latest docs when Accept: text/markdown', () => {
  const r = resolveRoute('/docs/core/endpoints/', 'text/markdown, text/html;q=0.8', manifest);
  assert.deepEqual(r, {
    kind: 'asset',
    pathname: '/docs/core/endpoints.md',
    varyAccept: true,
    markdownFallback: '/docs/core/endpoints/',
  });
});

test('serves index.md for /docs/ when Accept: text/markdown', () => {
  const r = resolveRoute('/docs/', 'text/markdown', manifest);
  assert.deepEqual(r, {
    kind: 'asset',
    pathname: '/docs/index.md',
    varyAccept: true,
    markdownFallback: '/docs/',
  });
});

test('temporarily 302-redirects explicit current latest version alias to /docs/', () => {
  const r = resolveRoute('/docs/v0.7/core/endpoints/', 'text/html', manifest);
  assert.deepEqual(r, {
    kind: 'redirect',
    location: '/docs/core/endpoints/',
    status: 302,
  });
});

test('routes legacy version to R2 snapshot with markdown negotiation', () => {
  const r = resolveRoute('/docs/v0.6/core/endpoints', 'text/markdown', manifest);
  assert.deepEqual(r, {
    kind: 'snapshot',
    version: 'v0.6',
    relPath: 'core/endpoints',
    wantsMarkdown: true,
  });
});

test('routes /docs/next to R2 snapshot even when prerelease is hidden from dropdown', () => {
  const r = resolveRoute('/docs/next/core/endpoints', 'text/html', manifest);
  assert.deepEqual(r, {
    kind: 'snapshot',
    version: 'next',
    relPath: 'core/endpoints',
    wantsMarkdown: false,
  });
});

test('routes /docs/next to R2 snapshot when prerelease is active', () => {
  const active = {
    ...manifest,
    prerelease: { id: 'next', label: 'v0.8.0-rc.1', path: '/docs/next/' },
  };
  const r = resolveRoute('/docs/next/core/endpoints', 'text/html', active);
  assert.deepEqual(r, {
    kind: 'snapshot',
    version: 'next',
    relPath: 'core/endpoints',
    wantsMarkdown: false,
  });
});

test('routes /media/* to media bucket', () => {
  const r = resolveRoute('/media/studio-demo-a1b2c3.mp4', '*/*', manifest);
  assert.deepEqual(r, {
    kind: 'media',
    key: 'studio-demo-a1b2c3.mp4',
  });
});

test('blocks path traversal attempts', () => {
  assert.deepEqual(resolveRoute('/docs/v0.6/../secret', '*/*', manifest), {
    kind: 'bad_request',
  });
  assert.deepEqual(resolveRoute('/media/%2e%2e/secret', '*/*', manifest), {
    kind: 'bad_request',
  });
});

test('buildDynamicManifest discovers archived versions and next from R2 pointers', () => {
  const m = buildDynamicManifest('v0.10', [
    'pointers/v0.8',
    'pointers/v0.10',
    'pointers/v0.11',
    'pointers/v0.9',
    'pointers/next',
    'pointers/ignored',
  ]);
  assert.deepEqual(m, {
    latest: 'v0.10',
    prerelease: { id: 'next', label: 'next', path: '/docs/next/' },
    versions: [
      { id: 'v0.10', label: 'v0.10 (Latest)', path: '/docs/', status: 'latest' },
      { id: 'v0.9', label: 'v0.9', path: '/docs/v0.9/', status: 'legacy' },
      { id: 'v0.8', label: 'v0.8', path: '/docs/v0.8/', status: 'legacy' },
    ],
  });
});

test('buildDynamicManifest hides next when pointers/next is absent', () => {
  const m = buildDynamicManifest('v0.8', ['pointers/v0.8']);
  assert.deepEqual(m, {
    latest: 'v0.8',
    prerelease: null,
    versions: [
      { id: 'v0.8', label: 'v0.8 (Latest)', path: '/docs/', status: 'latest' },
    ],
  });
});
