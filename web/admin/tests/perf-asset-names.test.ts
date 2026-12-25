import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it } from 'vitest';

// The origin lets a browser keep every bundle file for a year without asking
// again (`deploy/Caddyfile`, `@spa_asset`), so the bundle gate refuses a build
// that emits a name no content hash protects.

let root = '';

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'romeka-asset-names-'));
  // The gate measures the `dist` beside its own directory.
  cpSync('perf', join(root, 'perf'), { recursive: true });
  mkdirSync(join(root, 'dist', '.vite'), { recursive: true });
  mkdirSync(join(root, 'dist', 'assets'));
  writeFileSync(
    join(root, 'dist', 'index.html'),
    '<script type="module" src="./assets/index-1G2dtLpv.js"></script>',
  );
  writeFileSync(
    join(root, 'dist', '.vite', 'manifest.json'),
    JSON.stringify({
      'index.html': { file: 'assets/index-1G2dtLpv.js', name: 'index', isEntry: true },
      '_account-messages.js': { file: 'assets/account-messages.js', name: 'account-messages' },
    }),
  );
  emit('index-1G2dtLpv.js');
});

afterEach(() => {
  rmSync(root, { recursive: true, force: true });
});

const emit = (name: string) => {
  writeFileSync(join(root, 'dist', 'assets', name), 'x');
};

const gate = () => spawnSync('node', [join(root, 'perf', 'bundle.mjs')], { encoding: 'utf8' });

it('passes a build whose every asset name carries a content hash', () => {
  emit('advanced--lGTQx3N.js');
  emit('es-C_jINcma.js');
  emit('canvas-D7LDLAF-.css');
  const run = gate();
  expect(run.stderr).toBe('');
  expect(run.status).toBe(0);
});

it.each([
  ['a script', 'plain.js'],
  ['a style sheet', 'plain.css'],
  ['a file that is neither', 'logo.svg'],
  // "messages" is eight characters, so the shape of the name alone passes it.
  ['a chunk name that ends like a hash', 'account-messages.js'],
])('refuses %s with no content hash in its name', (_kind, name) => {
  emit(name);
  const run = gate();
  expect(run.stderr).toContain(`asset ${name} has no content hash in its name`);
  expect(run.status).toBe(1);
});
