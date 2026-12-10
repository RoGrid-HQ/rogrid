import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

export const SITE_URL = 'https://rogrid.dev';

function readCargoMinorVersion(): string {
  const cargoPath = resolve(process.cwd(), '..', 'Cargo.toml');
  const raw = readFileSync(cargoPath, 'utf8');
  const section = raw.split(/\[workspace\.package\]/)[1] || raw;
  const match = section.match(/^\s*version\s*=\s*"(\d+)\.(\d+)\.\d+[^"]*"/m);
  if (!match) {
    throw new Error(`Could not find [workspace.package] version in ${cargoPath}`);
  }
  return `v${match[1]}.${match[2]}`;
}

export function getDocsBase(): string {
  const raw = (process.env.DOCS_BASE || '/docs').trim().replace(/\/+$/, '');
  return raw.startsWith('/') ? raw : `/${raw}`;
}

export function getDocsVersion(): string {
  const env = process.env.DOCS_VERSION?.trim();
  if (env) return env;
  return readCargoMinorVersion();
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

export function cleanMdxForMarkdown(mdx: string): string {
  return mdx
    .replace(/^import\s+[^\n]+\n?/gm, '')
    .replace(/<StackBar\b[^>]*\/>\s*\n?/g, '')
    .replace(/<Tabs\b[^>]*>\s*\n?/g, '')
    .replace(/<\/Tabs>\s*\n?/g, '\n')
    .replace(/<TabItem\b[^>]*label=["']([^"']+)["'][^>]*>\s*\n?/g, '#### $1\n\n')
    .replace(/<\/TabItem>\s*\n?/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}
