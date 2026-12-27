/**
 * Files from this computer on the files screens of both modes
 * (`pages/import/upload/computer-files.tsx`): the first file that arrives
 * adds a staging source to the plan, and each arrival looks at the files
 * again once that plan is saved, so the counts on screen include it.
 */
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { asRecord } from '../src/api/parse';
import { ImportPage } from '../src/pages/import/page';
import { LOOK_EVERY_MS } from '../src/pages/import/upload/computer-files';
import { shortWaits } from './import-short-waits';
import { scenario } from './import-simple-scenarios';
import { PATH, simpleServer } from './import-simple-server';
import { loadFixture } from './loadFixture';
import { installFetch, jsonResponse, requestUrl, sentSize } from './stub';
import type { Handler } from './stub';

shortWaits();

const UPLOADS = `${PATH}/uploads`;

/** The Simple server, with a one-upload tus area and a scan route. */
const withUploads = (inner: Handler): { readonly handler: Handler; readonly calls: string[] } => {
  const calls: string[] = [];
  let offset = 0;
  const handler: Handler = (url, init) => {
    const method = init?.method ?? 'GET';
    calls.push(`${method} ${url.pathname}`);
    if (url.pathname === UPLOADS && method === 'GET') {
      return jsonResponse({ uploads: [], used: 0, limit: { file: 2 * 1024 ** 3, total: 50 * 1024 ** 3 } });
    }
    if (url.pathname === UPLOADS && method === 'POST') {
      offset = 0;
      return new Response(null, { status: 201, headers: { Location: `${UPLOADS}/u1` } });
    }
    if (url.pathname === `${UPLOADS}/u1`) {
      if (method === 'PATCH') {
        offset += sentSize(init);
      }
      return new Response(null, { status: method === 'HEAD' ? 200 : 204, headers: { 'Upload-Offset': String(offset), 'Upload-Length': '4' } });
    }
    if (url.pathname === `${PATH}/scan`) {
      return jsonResponse(loadFixture('import/scan.json'));
    }
    return inner(url, init);
  };
  return { handler, calls };
};

const choose = (files: readonly File[]): void => {
  const input = document.querySelector('input[type="file"][multiple]');
  if (input === null) {
    throw new Error('no file input');
  }
  fireEvent.change(input, { target: { files } });
};

const sourcesOf = (plan: Record<string, unknown> | undefined): unknown => (plan === undefined ? undefined : plan['sources']);

afterEach(() => {
  vi.useRealTimers();
  window.location.hash = '';
});

/** Simple's Files screen, and Advanced's Structure at the archive's node, which holds the sources. */
describe.each([
  ['simple', 'files', null],
  ['advanced', 'structure', '{"node":"archive"}'],
] as const)('files from this computer in %s', (mode, screenId, node) => {
  it('adds a staging source with the first file, then looks at the files again and counts again', async () => {
    const server = simpleServer(scenario('meera', 9));
    const { handler, calls } = withUploads(server.handler);
    installFetch(handler);
    window.location.hash = `#/import/1/${mode}/${screenId}${node === null ? '' : `/${node}`}`;
    render(<ImportPage param="1" rest={['1', mode, screenId]} />);
    expect(await screen.findByRole('button', { name: 'Choose files' }, { timeout: 5000 })).toBeInTheDocument();
    expect(calls).not.toContain(`POST ${PATH}/scan`);

    choose([new File(['abcd'], 'a_001.tif')]);
    await waitFor(() => {
      expect(sourcesOf(server.saved.at(-1))).toEqual([
        { id: 's1', kind: 'folder', root: 'archive', path: '' },
        { id: 's2', kind: 'staging' },
      ]);
    }, { timeout: 5000 });
    await waitFor(() => {
      expect(calls.filter((call) => call === `POST ${PATH}/scan`)).toHaveLength(1);
    }, { timeout: 5000 });
    const scanAt = calls.indexOf(`POST ${PATH}/scan`);
    await waitFor(() => {
      expect(calls.slice(scanAt + 1)).toContain(`POST ${PATH}/preview`);
    });
    if (mode === 'simple') {
      expect(await screen.findByText(/Files from this computer$/, { selector: 'b' })).toBeInTheDocument();
    }
  });
});

describe('a second file', () => {
  it('looks again without adding another source, and the counts are read again', async () => {
    const server = simpleServer(scenario('meera', 9));
    const { handler, calls } = withUploads(server.handler);
    installFetch(handler);
    render(<ImportPage param="1" rest={['1', 'simple', 'files']} />);
    await screen.findByRole('button', { name: 'Choose files' }, { timeout: 5000 });
    choose([new File(['abcd'], 'a_001.tif')]);
    await waitFor(() => {
      expect(calls.filter((call) => call === `POST ${PATH}/scan`)).toHaveLength(1);
    }, { timeout: 5000 });
    const saves = server.saved.length;
    choose([new File(['efgh'], 'a_002.tif')]);
    await waitFor(() => {
      expect(calls.filter((call) => call === `POST ${PATH}/scan`)).toHaveLength(2);
    }, { timeout: 5000 });
    const second = calls.lastIndexOf(`POST ${PATH}/scan`);
    await waitFor(() => {
      expect(calls.slice(second + 1)).toContain(`POST ${PATH}/preview`);
    });
    expect(server.saved.length).toBe(saves);
    expect(asRecord(server.saved.at(-1), [])['sources']).toHaveLength(2);
  });
});


const SCAN = `POST ${PATH}/scan`;
const PREVIEW = `POST ${PATH}/preview`;
const files = (count: number, first = 0): File[] => Array.from({ length: count }, (_, n) => new File(['abcd'], `b_${String(first + n)}.tif`));

/**
 * The Simple server with a tus area for any number of files, each its own
 * upload. A file whose name `held` returns true for never finishes until its
 * request is aborted; `refused` ones answer 413.
 */
const manyUploads = (held: (name: string) => boolean = () => false, refused: (name: string) => boolean = () => false): { readonly calls: string[]; readonly handler: SlowHandler } => {
  const inner = simpleServer(scenario('meera', 9)).handler;
  const names: string[] = [];
  const calls: string[] = [];
  const handler: SlowHandler = (url, init) => {
    const method = init?.method ?? 'GET';
    calls.push(`${method} ${url.pathname.startsWith(`${UPLOADS}/`) ? 'file' : url.pathname}`);
    if (url.pathname === UPLOADS && method === 'GET') {
      return jsonResponse({ uploads: [], used: 0, limit: { file: 2 * 1024 ** 3, total: 50 * 1024 ** 3 } });
    }
    if (url.pathname === UPLOADS) {
      const metadata = new Headers(init?.headers).get('Upload-Metadata') ?? '';
      const name = atob(metadata.split(' ')[1]?.split(',')[0] ?? '');
      if (refused(name)) {
        return jsonResponse({ errors: { error: 'refused' }, code: 'fileTooLarge', limit: 3 }, { status: 413 });
      }
      names.push(name);
      return new Response(null, { status: 201, headers: { Location: `${UPLOADS}/${String(names.length - 1)}` } });
    }
    if (url.pathname.startsWith(`${UPLOADS}/`)) {
      if (method === 'PATCH' && held(names[Number(url.pathname.split('/').at(-1))] ?? '')) {
        return new Promise<Response>((_, reject) => {
          init?.signal?.addEventListener('abort', () => { reject(new DOMException('aborted', 'AbortError')); });
        });
      }
      return new Response(null, { status: method === 'HEAD' ? 200 : 204, headers: { 'Upload-Offset': method === 'HEAD' ? '0' : '4', 'Upload-Length': '4' } });
    }
    return url.pathname === `${PATH}/scan` ? jsonResponse(loadFixture('import/scan.json')) : inner(url, init);
  };
  return { calls, handler };
};

type SlowHandler = (url: URL, init: RequestInit | undefined) => Response | Promise<Response>;

const looks = (calls: readonly string[]): number => calls.filter((call) => call === SCAN).length;

/** The files screen with one file sent and counted, so the plan reads this computer's files. */
const opened = async (server: { readonly calls: string[]; readonly handler: SlowHandler }): Promise<{ readonly leave: () => void; readonly close: () => void }> => {
  vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => server.handler(requestUrl(input), init));
  const { rerender, unmount } = render(<ImportPage param="1" rest={['1', 'simple', 'files']} />);
  await screen.findByRole('button', { name: 'Choose files' }, { timeout: 5000 });
  choose([new File(['abcd'], 'a.tif')]);
  await waitFor(() => { expect(looks(server.calls)).toBe(1); }, { timeout: 5000 });
  await screen.findByText(/^We looked again/);
  return { leave: () => { rerender(<ImportPage param="1" rest={['1', 'simple', 'structure']} />); }, close: unmount };
};

const arrived = (count: number): Promise<HTMLElement> => screen.findByText(new RegExp(`Files finished: ${String(count)} of`), {}, { timeout: 5000 });
const settled = (): Promise<void> => act(() => new Promise<void>((resolve) => { setTimeout(resolve, 100); }));

describe('many files, one after the other', () => {
  it('share looks, and the last look comes after the last file', async () => {
    const server = manyUploads();
    await opened(server);
    choose(files(40));
    await arrived(41);
    await settled();
    expect(looks(server.calls)).toBe(2);
    expect(server.calls.lastIndexOf(SCAN)).toBeGreaterThan(server.calls.lastIndexOf('PATCH file'));
    expect(server.calls.lastIndexOf(PREVIEW)).toBeGreaterThan(server.calls.lastIndexOf(SCAN));
  });

  it('are counted at once when the rest is paused, or cannot be sent', async () => {
    const server = manyUploads((name) => name === 'b_3.tif', (name) => name === 'b_2.tif');
    await opened(server);
    choose(files(4));
    await arrived(3);
    await settled();
    expect(looks(server.calls)).toBe(1);
    fireEvent.click(screen.getByRole('button', { name: 'Pause b_3.tif' }));
    await waitFor(() => { expect(looks(server.calls)).toBe(2); });
  });

  it('are counted within the interval while a large one is still on its way', async () => {
    const server = manyUploads((name) => name === 'b_2.tif');
    await opened(server);
    vi.useFakeTimers({ shouldAdvanceTime: true });
    choose(files(3));
    await arrived(3);
    expect(looks(server.calls)).toBe(1);
    await act(() => vi.advanceTimersByTimeAsync(LOOK_EVERY_MS));
    expect(looks(server.calls)).toBe(2);
    await act(() => vi.advanceTimersByTimeAsync(LOOK_EVERY_MS * 3));
    expect(looks(server.calls)).toBe(2);
  });

  it('are counted when the person goes to the next screen, which then reads the counts again', async () => {
    const server = manyUploads((name) => name === 'b_2.tif');
    const { leave } = await opened(server);
    choose(files(3));
    await arrived(3);
    expect(looks(server.calls)).toBe(1);
    leave();
    await waitFor(() => { expect(looks(server.calls)).toBe(2); });
    await waitFor(() => { expect(server.calls.lastIndexOf(PREVIEW)).toBeGreaterThan(server.calls.lastIndexOf(SCAN) + 1); });
    await settled();
    expect(looks(server.calls)).toBe(2);
  });

  it('are counted when the tab closes', async () => {
    const server = manyUploads((name) => name === 'b_2.tif');
    await opened(server);
    choose(files(3));
    await arrived(3);
    window.dispatchEvent(new Event('pagehide'));
    expect(looks(server.calls)).toBe(2);
  });
});

describe('leaving during a look', () => {
  it('looks once more for the file that arrived meanwhile, and the next screen counts it', async () => {
    const server = manyUploads();
    let release = (): void => undefined;
    let hold = false;
    const { leave } = await opened({
      calls: server.calls,
      handler: async (url, init) => {
        const answer = await server.handler(url, init);
        if (hold && url.pathname === `${PATH}/scan`) {
          hold = false;
          await new Promise<void>((resolve) => { release = resolve; });
        }
        return answer;
      },
    });
    hold = true;
    choose(files(1));
    await waitFor(() => { expect(looks(server.calls)).toBe(2); });
    choose(files(1, 1));
    await arrived(3);
    leave();
    release();
    await waitFor(() => { expect(looks(server.calls)).toBe(3); });
    await waitFor(() => { expect(server.calls.lastIndexOf(PREVIEW)).toBeGreaterThan(server.calls.lastIndexOf(SCAN)); });
  });
});

describe('a count that cannot be read', () => {
  it('leaves the sending alone, and the next look counts again', async () => {
    const server = manyUploads();
    let hold = true;
    let release = (): void => undefined;
    let dropped = 0;
    await opened({
      calls: server.calls,
      handler: async (url, init) => {
        if (url.pathname === `${PATH}/preview` && looks(server.calls) === 2 && dropped < 2) {
          dropped += 1;
          throw new TypeError('Failed to fetch');
        }
        if (hold && looks(server.calls) === 2 && init?.method === 'PATCH') {
          await new Promise<void>((resolve) => { release = resolve; });
        }
        return server.handler(url, init);
      },
    });
    choose(files(1));
    await screen.findByRole('alert', {}, { timeout: 5000 });
    choose(files(1, 1));
    await waitFor(() => { expect(server.calls.filter((call) => call === `POST ${UPLOADS}`)).toHaveLength(3); });
    hold = false;
    release();
    await arrived(3);
    await waitFor(() => { expect(looks(server.calls)).toBe(3); });
    await waitFor(() => { expect(screen.queryByRole('alert')).toBeNull(); });
  });

  it('can be asked for again when no file is on its way', async () => {
    const server = manyUploads();
    let dropped = 0;
    await opened({
      calls: server.calls,
      handler: (url, init) => {
        if (url.pathname === `${PATH}/preview` && looks(server.calls) === 2 && dropped < 2) {
          dropped += 1;
          throw new TypeError('Failed to fetch');
        }
        return server.handler(url, init);
      },
    });
    choose(files(1));
    await screen.findByRole('alert', {}, { timeout: 5000 });
    fireEvent.click(screen.getByRole('button', { name: 'Look at the files again' }));
    await waitFor(() => { expect(screen.queryByRole('alert')).toBeNull(); });
    expect(looks(server.calls)).toBe(3);
  });
});
