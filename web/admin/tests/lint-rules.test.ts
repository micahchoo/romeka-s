/**
 * The boundaries that ESLint enforces: each file in `tests/lint` breaks one of
 * them. One run lints them all, because a start of ESLint takes seconds.
 */
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import { isRecord, isUnknownArray } from '../src/api/parse';

const FILES = ['tests/lint/import-annotations-wire.ts', 'tests/lint/field-name-raw-label.ts'];

let status: number | null = null;
let refusals: readonly { readonly file: string; readonly rule: unknown; readonly message: string }[] = [];

beforeAll(() => {
  const eslint = resolve(process.cwd(), 'node_modules', 'eslint', 'bin', 'eslint.js');
  const result = spawnSync(process.execPath, [eslint, '--no-ignore', '--no-warn-ignored', '--format', 'json', ...FILES], {
    cwd: process.cwd(),
    encoding: 'utf8',
  });
  status = result.status;
  const files: unknown = JSON.parse(result.stdout);
  refusals = (isUnknownArray(files) ? files : []).flatMap((one) => {
    const messages = isRecord(one) ? one['messages'] : [];
    return (isUnknownArray(messages) ? messages : []).filter(isRecord).map((message) => ({
      file: isRecord(one) ? String(one['filePath']) : '',
      rule: message['ruleId'],
      message: String(message['message']),
    }));
  });
}, 60_000);

const refusalsOf = (file: string): typeof refusals => refusals.filter((one) => one.file.endsWith(file));

describe('ESLint', () => {
  it('refuses a file outside the annotations folder that imports wire.ts', () => {
    expect(status).toBe(1);
    expect(refusalsOf('import-annotations-wire.ts').map((one) => one.rule)).toContain('no-restricted-imports');
  });

  it('refuses a page that reads the vocabulary label of a field itself', () => {
    expect(status).toBe(1);
    expect(refusalsOf('field-name-raw-label.ts').filter((one) => one.message.includes('Name a field with plainName'))).toHaveLength(2);
  });
});
