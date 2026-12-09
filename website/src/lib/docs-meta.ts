import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

export interface VersionEntry {
  id: string;
  label: string;
  path: string;
  status: 'latest' | 'legacy' | 'prerelease';
}

export interface VersionsManifest {
  latest: string;
  prerelease: { id: string; label: string; path: string } | null;
  versions: VersionEntry[];
}

export const SITE_URL = 'https://rogrid.dev';

export function readVersionsManifest(): VersionsManifest {
  const manifestPath = resolve(process.cwd(), 'versions.json');
  return JSON.parse(readFileSync(manifestPath, 'utf8')) as VersionsManifest;
}

export function getDocsBase(): string {
  const raw = (process.env.DOCS_BASE || '/docs').trim().replace(/\/+$/, '');
  return raw.startsWith('/') ? raw : `/${raw}`;
}

export function getDocsVersion(): string {
  const env = process.env.DOCS_VERSION?.trim();
  if (env) return env;
  return readVersionsManifest().latest || 'v0.8';
}

export function docEntrySlug(id: string): string {
  const cleaned = id
    .replace(/\\/g, '/')
    .replace(/\.(md|mdx)$/i, '')
    .replace(/(^|\/)index$/i, '');
  return cleaned;
}

export function docEntryMdSlug(id: string): string {
  const slug = docEntrySlug(id);
  return slug === '' ? 'index' : slug;
}

export function docEntryHtmlPath(base: string, id: string): string {
  const slug = docEntrySlug(id);
  return slug === '' ? `${base}/` : `${base}/${slug}/`;
}

export function docEntryMdPath(base: string, id: string): string {
  return `${base}/${docEntryMdSlug(id)}.md`;
}

export function rewriteDocsBaseLinks(markdown: string, base: string): string {
  if (base === '/docs') return markdown;
  return markdown.replace(/\]\(\/docs(\/[^)\s]*)?\)/g, (_, rest) => `](${base}${rest || '/'})`);
}
