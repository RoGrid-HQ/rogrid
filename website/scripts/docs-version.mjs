import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

/**
 * Reads `[workspace.package] version = "X.Y.Z"` from the root Cargo.toml
 * and returns the minor docs version string `"vX.Y"`.
 */
export function readCargoMinorVersion() {
  const cargoPath = resolve(import.meta.dirname, '..', '..', 'Cargo.toml');
  const raw = readFileSync(cargoPath, 'utf8');
  const section = raw.split(/\[workspace\.package\]/)[1] || raw;
  const match = section.match(/^\s*version\s*=\s*"(\d+)\.(\d+)\.\d+[^"]*"/m);
  if (!match) {
    throw new Error(`Could not find [workspace.package] version in ${cargoPath}`);
  }
  return `v${match[1]}.${match[2]}`;
}

export function buildBaseManifest(latest = readCargoMinorVersion()) {
  return {
    latest,
    prerelease: null,
    versions: [
      {
        id: latest,
        label: `${latest} (Latest)`,
        path: '/docs/',
        status: 'latest',
      },
    ],
  };
}
