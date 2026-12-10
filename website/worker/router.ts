export interface VersionsManifest {
  latest: string;
  prerelease: { id: string; label: string; path: string } | null;
  versions: Array<{
    id: string;
    label: string;
    path: string;
    status: 'latest' | 'legacy' | 'prerelease';
  }>;
}

export type RouteDecision =
  | { kind: 'redirect'; location: string; status: 302 }
  | { kind: 'asset'; pathname: string; varyAccept: boolean; markdownFallback?: string }
  | { kind: 'snapshot'; version: string; relPath: string; wantsMarkdown: boolean }
  | { kind: 'media'; key: string }
  | { kind: 'bad_request' };

const SNAPSHOT_VERSION_RE = /^\/docs\/(next|v\d+\.\d+)(\/.*)?$/;
const ASSET_EXT_RE = /\.[a-z0-9]+$/i;
const MINOR_VERSION_RE = /^v(\d+)\.(\d+)$/;
const POINTER_MINOR_RE = /^pointers\/v(\d+)\.(\d+)$/;

export function buildDynamicManifest(latest: string, pointerKeys: string[]): VersionsManifest {
  const latestMatch = MINOR_VERSION_RE.exec(latest);
  const latestMajor = latestMatch ? Number(latestMatch[1]) : null;
  const latestMinor = latestMatch ? Number(latestMatch[2]) : null;

  let hasNext = false;
  const legacy: Array<{ id: string; major: number; minor: number }> = [];
  const seen = new Set<string>();

  for (const key of pointerKeys) {
    if (key === 'pointers/next') {
      hasNext = true;
      continue;
    }
    const match = POINTER_MINOR_RE.exec(key);
    if (!match) continue;
    const major = Number(match[1]);
    const minor = Number(match[2]);
    const id = `v${major}.${minor}`;
    if (id === latest || seen.has(id)) continue;
    // Never mark a version newer than `latest` (e.g. a pre-release branch snapshot) as legacy.
    if (
      latestMajor !== null &&
      latestMinor !== null &&
      (major > latestMajor || (major === latestMajor && minor >= latestMinor))
    ) {
      continue;
    }
    seen.add(id);
    legacy.push({ id, major, minor });
  }

  legacy.sort((a, b) => (b.major - a.major) || (b.minor - a.minor));

  return {
    latest,
    prerelease: hasNext ? { id: 'next', label: 'next', path: '/docs/next/' } : null,
    versions: [
      { id: latest, label: `${latest} (Latest)`, path: '/docs/', status: 'latest' },
      ...legacy.map((v) => ({
        id: v.id,
        label: v.id,
        path: `/docs/${v.id}/`,
        status: 'legacy' as const,
      })),
    ],
  };
}

export function wantsMarkdownResponse(acceptHeader: string | null): boolean {
  if (!acceptHeader) return false;
  const lower = acceptHeader.toLowerCase();
  if (!lower.includes('text/markdown')) return false;
  // Respect explicit q=0 rejection.
  if (/text\/markdown\s*;\s*q=0(?:\.0+)?(?:\s|,|$)/.test(lower)) return false;
  return true;
}

export function hasUnsafePathSegment(pathname: string): boolean {
  if (pathname.includes('\0') || pathname.includes('\\')) return true;
  let decoded = pathname;
  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return true;
  }
  if (decoded.includes('\0') || decoded.includes('\\')) return true;
  return decoded.split('/').some((seg) => seg === '..' || seg === '.');
}

export function htmlPathToMdPath(base: string, pathname: string): string | null {
  const cleanBase = base.replace(/\/+$/, '');
  const trimmed = pathname.replace(/\/+$/, '');
  if (trimmed === cleanBase) {
    return `${cleanBase}/index.md`;
  }
  if (!trimmed.startsWith(`${cleanBase}/`)) {
    return null;
  }
  const rest = trimmed.slice(cleanBase.length + 1);
  if (ASSET_EXT_RE.test(rest)) {
    return null;
  }
  return `${cleanBase}/${rest}.md`;
}

export function resolveRoute(
  pathname: string,
  acceptHeader: string | null,
  manifest: VersionsManifest,
): RouteDecision {
  if (hasUnsafePathSegment(pathname)) {
    return { kind: 'bad_request' };
  }

  if (pathname.startsWith('/media/')) {
    const key = pathname.slice('/media/'.length);
    if (!key) return { kind: 'bad_request' };
    return { kind: 'media', key };
  }

  const wantsMd = wantsMarkdownResponse(acceptHeader);
  const versionMatch = SNAPSHOT_VERSION_RE.exec(pathname);

  if (versionMatch) {
    const ver = versionMatch[1];
    const rest = versionMatch[2] || '/';

    // Explicit alias for the current latest version -> temporary 302 to /docs/...
    if (ver === manifest.latest) {
      return {
        kind: 'redirect',
        location: `/docs${rest}`,
        status: 302,
      };
    }

    return {
      kind: 'snapshot',
      version: ver,
      relPath: rest.replace(/^\/+/, ''),
      wantsMarkdown: wantsMd,
    };
  }

  if (pathname === '/docs' || pathname.startsWith('/docs/')) {
    const mdPath = wantsMd ? htmlPathToMdPath('/docs', pathname) : null;
    if (mdPath) {
      return {
        kind: 'asset',
        pathname: mdPath,
        varyAccept: true,
        markdownFallback: pathname,
      };
    }
    return {
      kind: 'asset',
      pathname,
      varyAccept: !ASSET_EXT_RE.test(pathname),
    };
  }

  return {
    kind: 'asset',
    pathname,
    varyAccept: false,
  };
}
