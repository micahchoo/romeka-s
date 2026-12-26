/**
 * For tests that hold the clock with `vi.useFakeTimers()`: only the test moves it, so a slow
 * machine cannot run a timer early. Testing Library's `findBy…` and `waitFor` need a clock that
 * runs, so such a test waits with `soon`.
 */
import { act } from '@testing-library/react';
import { vi } from 'vitest';

/** Taken before a test replaces it. */
const realSetTimeout = globalThis.setTimeout;

const ROUNDS = 1000;

/** Waits, with the clock held, until `look` finds something, and answers that. */
export const soon = async <T>(look: () => T | null): Promise<T> => {
  for (let round = 0; round < ROUNDS; round += 1) {
    const found = look();
    if (found !== null) {
      return found;
    }
    await act(async () => {
      await new Promise<void>((resolve) => { realSetTimeout(resolve, 5); });
      await vi.advanceTimersByTimeAsync(0);
    });
  }
  throw new Error(`not found while the clock was held: ${look.toString()}`);
};
