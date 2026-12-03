import type { APIRoute } from 'astro';
import { getCollection } from 'astro:content';
import {
  SITE_URL,
  docEntryMdPath,
  docEntrySlug,
  getDocsBase,
  getDocsVersion,
} from '../lib/docs-meta';

export const GET: APIRoute = async () => {
  const base = getDocsBase();
  const version = getDocsVersion();
  const entries = (await getCollection('docs')).sort((a, b) =>
    docEntrySlug(a.id).localeCompare(docEntrySlug(b.id)),
  );

  const lines: string[] = [
    `# RoGrid Documentation (${version})`,
    '',
    '> RoGrid is a typed Luau framework for Roblox games with zero-boilerplate networking, replicated state, and world tags.',
    '',
    `- Full single-file corpus (${version}): ${SITE_URL}${base}/llms-full.txt`,
    `- Version manifest: ${SITE_URL}/versions.json`,
    '',
    '## Pages',
    '',
  ];

  for (const entry of entries) {
    const url = `${SITE_URL}${docEntryMdPath(base, entry.id)}`;
    const desc = entry.data.description ? `: ${entry.data.description}` : '';
    lines.push(`- [${entry.data.title}](${url})${desc}`);
  }

  lines.push('');

  return new Response(lines.join('\n'), {
    headers: {
      'Content-Type': 'text/plain; charset=utf-8',
    },
  });
};
