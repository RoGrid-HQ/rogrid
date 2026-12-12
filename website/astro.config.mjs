import { createRequire } from 'node:module';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import starlightLinksValidator from 'starlight-links-validator';
import { readCargoMinorVersion } from './scripts/docs-version.mjs';

const requireFromWebsite = createRequire(resolve(import.meta.dirname, './package.json'));
const requireFromStarlight = createRequire(
  requireFromWebsite.resolve('@astrojs/starlight/components'),
);
const satteriExternalUrl = pathToFileURL(requireFromStarlight.resolve('satteri')).href;

function normalizeBase(raw) {
  const trimmed = (raw || '/docs').trim().replace(/\/+$/, '');
  return trimmed.startsWith('/') ? trimmed : `/${trimmed}`;
}

const docsBase = normalizeBase(process.env.DOCS_BASE);
const docsVersion = (process.env.DOCS_VERSION || readCargoMinorVersion()).trim();
process.env.DOCS_VERSION = docsVersion;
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

function realmBadgePlugin() {
  return {
    name: 'rogrid-realm-badge',
    hooks: {
      postprocessRenderedBlock: ({ codeBlock, renderData }) => {
        const title = String(codeBlock.props?.title ?? '');
        const match = /^src\/(?:(?:places|groups)\/[^/]+\/)?(server|client|shared|first)\//.exec(title);
        if (match) {
          renderData.blockAst.properties = {
            ...renderData.blockAst.properties,
            dataRealm: match[1],
          };
        }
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
  prefetch: { prefetchAll: true, defaultStrategy: 'hover' },
  vite: {
    plugins: [
      {
        name: 'rogrid-externalize-satteri',
        enforce: 'pre',
        resolveId(source) {
          if (source === 'satteri') {
            return { id: satteriExternalUrl, external: true };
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
      customCss: [
        '@fontsource-variable/inter/wght.css',
        '@fontsource-variable/inter/wght-italic.css',
        '@fontsource-variable/jetbrains-mono/wght.css',
        './src/styles/custom.css',
      ],
      expressiveCode: {
        themes: ['github-dark-default', 'github-light-default'],
        useStarlightUiThemeColors: false,
        plugins: [realmBadgePlugin()],
        styleOverrides: {
          borderRadius: '0.625rem',
          borderWidth: '1px',
          borderColor: 'var(--rg-line)',
          codeBackground: 'var(--rg-code-bg)',
          codeFontFamily: 'var(--__sl-font-mono)',
          codeFontSize: 'var(--sl-text-code)',
          codeLineHeight: '1.68',
          codePaddingBlock: '0.9rem',
          codePaddingInline: '1.125rem',
          uiFontFamily: 'var(--__sl-font)',
          focusBorder: 'var(--rg-focus)',
          frames: {
            editorBackground: 'var(--rg-code-bg)',
            terminalBackground: 'var(--rg-code-bg)',
            editorTabBarBackground: 'var(--rg-code-head)',
            terminalTitlebarBackground: 'var(--rg-code-head)',
            frameBoxShadowCssValue: 'none',
            tooltipSuccessBackground: 'var(--rg-ink)',
            tooltipSuccessForeground: 'var(--rg-bg)',
          },
        },
      },
      components: {
        Head: './src/components/Head.astro',
        PageFrame: './src/components/PageFrame.astro',
        Header: './src/components/Header.astro',
        TwoColumnContent: './src/components/TwoColumnContent.astro',
        ThemeSelect: './src/components/ThemeSelect.astro',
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
          label: 'Networking & Security',
          items: [
            { label: 'Events & Requests', slug: 'building/networking' },
            { label: 'Server Checks & Guards', slug: 'building/server-checks' },
            { label: 'Input Validation', slug: 'building/validation' },
          ],
        },
        {
          label: 'State & Persistence',
          items: [
            { label: 'Game & Player State', slug: 'building/state' },
            { label: 'UI Framework Bindings', slug: 'building/ui-bindings' },
            { label: 'DataStores & Saved State', slug: 'building/persistence' },
            { label: 'Custom DataStore Adapters', slug: 'building/custom-datastores' },
          ],
        },
        {
          label: 'World & Lifecycle',
          items: [
            { label: 'Tagged World Objects', slug: 'building/world-tags' },
            { label: 'Client Startup & ReplicatedFirst', slug: 'building/client-startup' },
            { label: 'Multi-Place Experiences', slug: 'building/multi-place' },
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
