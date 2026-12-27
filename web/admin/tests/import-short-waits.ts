/**
 * For the import screens, whose tests save many times: the wait of the plan store after the last
 * click, that of a typed pattern, and the time between two reads of a job are short here.
 * `import-plan-store.test.ts` and `import-run.test.tsx` hold the real waits, on a clock that only
 * the test moves.
 */
import { beforeEach, vi } from 'vitest';
import { TRY_DELAY_MS } from '../src/pages/import/advanced/pattern-editor';
import { SAVE_DELAY_MS } from '../src/pages/import/plan-store';
import { POLL_MS } from '../src/pages/import/run/use-live-import';

const SHORT_MS = 25;
const SHORTENED: readonly (number | undefined)[] = [SAVE_DELAY_MS, TRY_DELAY_MS, POLL_MS];

/** Longer than a short wait and the save after it, for a test that says nothing was sent. */
export const SETTLED_MS = 150;

export const shortWaits = (): void => {
  beforeEach(() => {
    const real = globalThis.setTimeout;
    const short = (run: () => void, ms?: number): ReturnType<typeof setTimeout> =>
      real(run, SHORTENED.includes(ms) ? SHORT_MS : ms);
    vi.stubGlobal('setTimeout', Object.assign(short, real));
  });
};
