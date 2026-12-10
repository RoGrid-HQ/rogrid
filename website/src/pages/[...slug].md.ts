import type { APIRoute, GetStaticPaths } from 'astro';
import { getCollection } from 'astro:content';
import {
  SITE_URL,
  cleanMdxForMarkdown,
  docEntryHtmlPath,
  docEntryMdSlug,
  getDocsBase,
  getDocsVersion,
  rewriteDocsBaseLinks,
} from '../lib/docs-meta';

export const getStaticPaths: GetStaticPaths = async () => {
  const entries = await getCollection('docs');
  return entries.map((entry) => ({
    params: { slug: docEntryMdSlug(entry.id) },
    props: { entry },
  }));
};

export const GET: APIRoute = ({ props }) => {
  const { entry } = props;
  const base = getDocsBase();
  const version = getDocsVersion();
  const pageUrl = `${SITE_URL}${docEntryHtmlPath(base, entry.id)}`;

  const parts = [`# ${entry.data.title}`];
  if (entry.data.description) {
    parts.push('', `> ${entry.data.description}`);
  }
  parts.push(
    '',
    `Version: ${version} | URL: ${pageUrl}`,
    '',
    rewriteDocsBaseLinks(cleanMdxForMarkdown(entry.body || ''), base),
    '',
  );

  return new Response(parts.join('\n'), {
    headers: {
      'Content-Type': 'text/markdown; charset=utf-8',
    },
  });
};
