import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import starlightLinksValidator from 'starlight-links-validator';

const versionsManifest = JSON.parse(
  readFileSync(resolve(import.meta.dirname, './versions.json'), 'utf8'),
);

function normalizeBase(raw) {
  const trimmed = (raw || '/docs').trim().replace(/\/+$/, '');
  return trimmed.startsWith('/') ? trimmed : `/${trimmed}`;
}

const docsBase = normalizeBase(process.env.DOCS_BASE);
const docsVersion = (process.env.DOCS_VERSION || versionsManifest.latest || 'v0.6').trim();
const docsNoIndex = process.env.DOCS_NOINDEX === 'true';
const outDir = `./dist${docsBase}`;

function rewriteDocsBaseIntegration() {
  return {
    name: 'rogrid-rewrite-docs-base',
    hooks: {
      'astro:config:setup': ({ config }) => {
        if (docsBase === '/docs') return;
        const mdastPlugins = config.markdown?.processor?.options?.mdastPlugins;
        if (!Array.isArray(mdastPlugins)) return;
        mdastPlugins.push({
          name: 'rogrid-rewrite-docs-base-links',
          link(node) {
            if (typeof node.url !== 'string') return;
            if (node.url === '/docs' || node.url === '/docs/') {
              return { ...node, url: `${docsBase}/` };
            }
            if (node.url.startsWith('/docs/')) {
              return { ...node, url: `${docsBase}${node.url.slice('/docs'.length)}` };
            }
          },
        });
      },
    },
  };
}

const head = [
  {
    tag: 'meta',
    attrs: {
      name: 'rogrid-docs-version',
      content: docsVersion,
    },
  },
  {
    tag: 'meta',
    attrs: {
      name: 'rogrid-docs-base',
      content: docsBase,
    },
  },
];

if (docsNoIndex) {
  head.push({
    tag: 'meta',
    attrs: {
      name: 'robots',
      content: 'noindex, follow',
    },
  });
}

export default defineConfig({
  site: 'https://rogrid.dev',
  base: docsBase,
  outDir,
  trailingSlash: 'ignore',
  integrations: [
    rewriteDocsBaseIntegration(),
    starlight({
      title: 'RoGrid',
      description: 'The typed Luau framework for Roblox games.',
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/RoGrid-HQ/rogrid',
        },
      ],
      head,
      customCss: ['./src/styles/custom.css'],
      markdown: {
        processedDirs: ['../docs'],
      },
      components: {
        SiteTitle: './src/components/SiteTitleWithVersion.astro',
        Banner: './src/components/VersionBanner.astro',
        PageTitle: './src/components/PageTitleWithMarkdown.astro',
      },
      plugins: [starlightLinksValidator()],
      sidebar: [
        {
          label: 'Overview',
          items: [{ label: 'Introduction', slug: 'index' }],
        },
        {
          label: 'Getting Started',
          items: [
            { label: 'Installation', slug: 'getting-started/installation' },
            { label: 'Quick Start', slug: 'getting-started/quick-start' },
            { label: 'Project Layout & Aliases', slug: 'getting-started/project-layout' },
          ],
        },
        {
          label: 'Core',
          items: [
            { label: 'Endpoints', slug: 'core/endpoints' },
            { label: 'Types & Validation', slug: 'core/types-validation' },
            { label: 'Replicated State', slug: 'core/replicated-state' },
            { label: 'World Tags', slug: 'core/world-tags' },
          ],
        },
        {
          label: 'Tooling',
          items: [
            { label: 'Studio Plugin', slug: 'tooling/studio-plugin' },
            { label: 'Sync & Package Adapters', slug: 'tooling/adapters' },
            { label: 'Ejecting', slug: 'tooling/ejecting' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'CLI Reference', slug: 'reference/cli' },
            { label: 'Configuration', slug: 'reference/config' },
            { label: 'Error Codes', slug: 'reference/error-codes' },
          ],
        },
      ],
    }),
  ],
});
