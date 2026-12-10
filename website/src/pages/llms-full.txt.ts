import type { APIRoute } from 'astro';
import { getCollection } from 'astro:content';
import {
  SITE_URL,
  cleanMdxForMarkdown,
  docEntryHtmlPath,
  docEntrySlug,
  getDocsBase,
  getDocsVersion,
  rewriteDocsBaseLinks,
} from '../lib/docs-meta';

export const GET: APIRoute = async () => {
  const base = getDocsBase();
  const version = getDocsVersion();
  const entries = (await getCollection('docs')).sort((a, b) =>
    docEntrySlug(a.id).localeCompare(docEntrySlug(b.id)),
  );

  const sections: string[] = [
    `# RoGrid Documentation (${version})`,
    '',
    `Source: ${SITE_URL}${base}/`,
    '',
  ];

  for (const entry of entries) {
    const pageUrl = `${SITE_URL}${docEntryHtmlPath(base, entry.id)}`;
    const body = rewriteDocsBaseLinks(cleanMdxForMarkdown(entry.body || ''), base);
    sections.push('---', '');
    sections.push(`# ${entry.data.title}`);
    if (entry.data.description) {
      sections.push('', `> ${entry.data.description}`);
    }
    sections.push('', `URL: ${pageUrl}`, '', body, '');
  }

  return new Response(sections.join('\n'), {
    headers: {
      'Content-Type': 'text/plain; charset=utf-8',
    },
  });
};
