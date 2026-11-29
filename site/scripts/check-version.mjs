// The site prints a version in two places that are built without the Rust
// workspace on disk: the download page's fallback and the prerendered heads.
// Both read `src/shared/version.ts`, so a stale constant would put an old
// release on the front page and in the social card.
//
// This check holds that constant against the two sources that actually decide
// the version: the generated changelog (always committed inside `site/`) and,
// when the rest of the repository is present, `rust/Cargo.toml`.

import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..');
const read = (p) => (fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : null);

function fail(message) {
  console.error(`check:version: ${message}`);
  process.exit(1);
}

const constant = read(path.join(ROOT, 'src', 'shared', 'version.ts'))?.match(
  /^export const VERSION = '([^']+)'/m,
)?.[1];
if (!constant) fail('cannot read VERSION from src/shared/version.ts');

const generated = read(path.join(ROOT, 'src', 'pages', 'changelog', 'changelog.generated.ts'));
if (!generated) fail('changelog.generated.ts is missing; run `bun run sync:changelog`');

const release = generated
  .split(/\n  \{\n/)
  .slice(1)
  .map((block) => ({
    version: block.match(/"version": "([^"]+)"/)?.[1],
    unreleased: /"unreleased": true/.test(block),
  }))
  .find((entry) => entry.version && !entry.unreleased);
if (!release) fail('the generated changelog has no released version');

const manifest = read(path.join(ROOT, '..', 'rust', 'Cargo.toml'))?.match(
  /^version = "([^"]+)"/m,
)?.[1];

const rows = [
  ['src/shared/version.ts', constant],
  ['changelog (newest release)', release.version],
  ...(manifest ? [['rust/Cargo.toml', manifest]] : []),
];
for (const [source, version] of rows) console.log(`  ${version.padEnd(12)} ${source}`);

const stale = rows.filter(([, version]) => version !== release.version);
if (stale.length > 0) {
  fail(
    `${stale.map(([source, v]) => `${source} says ${v}`).join(', ')}; the release is ${release.version}. ` +
      `Set VERSION in src/shared/version.ts to ${release.version}.`,
  );
}

console.log(`check:version: ${constant} agrees across ${rows.length} sources.`);
