import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import starlightLinksValidator from 'starlight-links-validator';

const websiteAnchor = resolve(import.meta.dirname, './package.json');
const requireFromWebsite = createRequire(websiteAnchor);
const requireFromStarlight = createRequire(
  requireFromWebsite.resolve('@astrojs/starlight/components'),
);
const satteriExternalUrl = pathToFileURL(requireFromStarlight.resolve('satteri')).href;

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

function diagnosticHeadingIdsIntegration() {
  return {
    name: 'rogrid-diagnostic-heading-ids',
    hooks: {
      'astro:config:setup': ({ config }) => {
        const hastPlugins = config.markdown?.processor?.options?.hastPlugins;
        if (!Array.isArray(hastPlugins)) return;
        hastPlugins.push({
          name: 'rogrid-diagnostic-heading-ids-plugin',
          element: {
            filter: ['h3'],
            visit(node, ctx) {
              const text = ctx.textContent(node).trim();
              if (/^[a-z]+\/[a-z0-9-]+$/.test(text)) {
                ctx.setProperty(node, 'id', text.replace('/', '-'));
              }
            },
          },
        });
      },
    },
  };
}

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
  vite: {
    plugins: [
      {
        name: 'rogrid-resolve-docs-starlight-components',
        enforce: 'pre',
        resolveId(source, importer) {
          if (source === 'satteri') {
            return { id: satteriExternalUrl, external: true };
          }
          if (
            source === '@astrojs/starlight/components' &&
            importer &&
            !importer.startsWith(import.meta.dirname)
          ) {
            return this.resolve(source, websiteAnchor, { skipSelf: true });
          }
        },
      },
    ],
  },
  integrations: [
    diagnosticHeadingIdsIntegration(),
    rewriteDocsBaseIntegration(),
    starlight({
      title: 'RoGrid',
      description: 'The modern Luau framework for building Roblox games.',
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
          label: 'Getting Started',
          items: [
            { label: 'Introduction', slug: 'index' },
            { label: 'Installation & Editor Setup', slug: 'getting-started/installation' },
            { label: 'Quickstart', slug: 'getting-started/quickstart' },
            { label: 'Project Structure', slug: 'getting-started/project-structure' },
          ],
        },
        {
          label: 'Building Your Game',
          items: [
            { label: 'Client-Server Networking', slug: 'building/networking' },
            { label: 'Validating Client Input', slug: 'building/validation' },
            { label: 'Game & Player State', slug: 'building/state' },
            { label: 'DataStores & Saved State', slug: 'building/persistence' },
            { label: 'Tagged World Objects', slug: 'building/world-tags' },
          ],
        },
        {
          label: 'Studio & Workflow',
          items: [
            { label: 'Roblox Studio Plugin', slug: 'workflow/studio-plugin' },
            { label: 'Live Inspector', slug: 'workflow/inspector' },
            { label: 'Sync Tools & Packages', slug: 'workflow/sync-and-packages' },
            { label: 'Ejecting to Plain Luau', slug: 'workflow/ejecting' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'CLI Commands', slug: 'reference/cli' },
            { label: 'Configuration (rogrid.toml)', slug: 'reference/config' },
            { label: 'Error Codes', slug: 'reference/error-codes' },
            { label: 'How RoGrid Works', slug: 'reference/how-rogrid-works' },
            { label: 'Benchmarks', slug: 'reference/benchmarks' },
          ],
        },
      ],
    }),
  ],
});
