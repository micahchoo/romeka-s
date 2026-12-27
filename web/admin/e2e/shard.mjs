/**
 * The spec files of one shard: `node e2e/shard.mjs 2/4` prints them for `npm run e2e --`.
 *
 * Playwright's own `--shard` divides by the number of tests, and two files take a fifth of
 * the whole time. Every file in `specs` goes to exactly one shard, the slowest first, each
 * to the shard with the least to do. A new spec needs no line here.
 */
import { readdirSync } from 'node:fs';
import { join } from 'node:path';

/** Seconds on a CI runner. A spec that is not here takes `OTHER`, and one that is gone counts for nothing. */
const SECONDS = {
  accessibility: 52,
  'archive-import': 42,
  'media-stage': 16,
  'content-blocks': 16,
  'live-canvas': 15,
  'annotations-region': 15,
  media: 12,
  'bulk-edit': 11,
  annotations: 10,
  'family-write': 10,
  'public-media': 9,
  'hero-media': 9,
};
const OTHER = 3;

const [index, total] = (process.argv[2] ?? '').split('/').map(Number);
if (!(index >= 1 && index <= total)) {
  throw new Error('usage: node e2e/shard.mjs <index>/<total>');
}

const seconds = (file) => SECONDS[file.replace('.spec.ts', '')] ?? OTHER;
const files = readdirSync(join(import.meta.dirname, 'specs'))
  .filter((file) => file.endsWith('.spec.ts'))
  .sort((a, b) => seconds(b) - seconds(a) || (a < b ? -1 : 1));

const shards = Array.from({ length: total }, () => ({ seconds: 0, files: [] }));
for (const file of files) {
  const least = shards.reduce((a, b) => (b.seconds < a.seconds ? b : a));
  least.seconds += seconds(file);
  least.files.push(file);
}
// Playwright reads each argument as a pattern for the path, so the folder keeps
// `media.spec.ts` from also naming `public-media.spec.ts`.
console.log(shards[index - 1].files.map((file) => `specs/${file}`).join('\n'));
