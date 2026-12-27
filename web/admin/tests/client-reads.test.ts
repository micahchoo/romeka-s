/**
 * Reads of one address asked for together share one request. A read that starts
 * after a write, or after any other answer, always asks the server again.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { signIn, signOut } from '../src/api/auth';
import { ApiClient, ApiError } from '../src/api/client';
import { jsonResponse } from './stub';

const SITE = '/api/sites/1';

/** A client whose answers wait until the test gives them, in the order asked. */
const heldClient = () => {
  const asked: { readonly method: string; readonly url: string; readonly answer: (body: unknown, status?: number) => void }[] = [];
  const fetchFn = vi.fn<typeof fetch>(
    (input, init) =>
      new Promise((done) => {
        asked.push({
          method: init?.method ?? 'GET',
          url: input instanceof Request ? input.url : String(input),
          answer: (body, status = 200) => {
            done(jsonResponse(body, { status }));
          },
        });
      }),
  );
  return { api: new ApiClient({ baseUrl: '', fetchFn }), asked };
};

afterEach(signOut);

describe('reads of one address', () => {
  it('asked for together share one request, and each caller gets its own copy', async () => {
    const { api, asked } = heldClient();
    const frame = api.requestJson(SITE);
    const page = api.requestJson(SITE);
    const other = api.requestJson('/api/sites/2');
    expect(asked.map((request) => request.url)).toEqual([SITE, '/api/sites/2']);

    asked[0]?.answer({ title: 'One' });
    asked[1]?.answer({ title: 'Two' });
    const [first, second] = await Promise.all([frame, page]);
    expect(first).toEqual({ title: 'One' });
    expect(second).toEqual(first);
    expect(second).not.toBe(first);
    expect(await other).toEqual({ title: 'Two' });
  });

  it('after a write never get the answer of a read from before it', async () => {
    const { api, asked } = heldClient();
    const before = api.requestJson(SITE);
    const write = api.writeJson('PATCH', SITE, { title: 'New' });
    asked[1]?.answer({ title: 'New' });
    await write;

    const after = api.requestJson(SITE);
    expect(asked.map((request) => request.method)).toEqual(['GET', 'PATCH', 'GET']);
    asked[2]?.answer({ title: 'New' });
    expect(await after).toEqual({ title: 'New' });
    asked[0]?.answer({ title: 'Old' });
    expect(await before).toEqual({ title: 'Old' });
  });

  it('after an answer from outside this client ask again too', async () => {
    const { api, asked } = heldClient();
    const before = api.requestJson(SITE);
    // An upload or an import has its own client; its answer is only another promise here.
    await Promise.resolve();
    const after = api.requestJson(SITE);
    expect(asked).toHaveLength(2);
    asked[0]?.answer({ title: 'Old' });
    asked[1]?.answer({ title: 'New' });
    expect([await before, await after]).toEqual([{ title: 'Old' }, { title: 'New' }]);
  });

  it('as another account are another request', () => {
    const { api, asked } = heldClient();
    void api.requestJson(SITE);
    signIn({ identity: 'a'.repeat(32), credential: 'b'.repeat(32) });
    void api.requestJson(SITE);
    expect(asked).toHaveLength(2);
  });

  it('that fail tell each caller, and the next read asks again', async () => {
    const { api, asked } = heldClient();
    const both = Promise.allSettled([api.requestJson(SITE), api.requestJson(SITE)]);
    asked[0]?.answer({ errors: { error: 'Refused' } }, 500);
    for (const result of await both) {
      expect(result.status === 'rejected' && result.reason instanceof ApiError && result.reason.message).toBe('Refused');
    }
    expect(asked).toHaveLength(1);

    const again = api.requestJson(SITE);
    asked[1]?.answer({ title: 'One' });
    expect(await again).toEqual({ title: 'One' });
  });
});
