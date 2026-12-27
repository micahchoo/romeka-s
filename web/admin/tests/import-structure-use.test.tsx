/**
 * "Use this structure" while the import's files are first looked at, and
 * until its save is read back. In neither time did a file change, so the
 * screen never says one did; and a suggestion counted before the look ended,
 * over no files, cannot be taken.
 */
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { asRecord } from '../src/api/parse';
import { ImportPage } from '../src/pages/import/page';
import { canonical } from '../src/pages/import/simple/structure-edits';
import { shortWaits } from './import-short-waits';
import { loadFixture } from './loadFixture';
import { jsonResponse, requestUrl } from './stub';

shortWaits();

const PATH = '/api/romeka/imports/1';
const CHANGED = 'Your files changed. Our new suggestion differs from yours.';

/** The import routes over one plan, whose files are counted once `finishLook` lets the scan end. */
const lookingServer = (looked: boolean): { readonly saved: Record<string, unknown>[]; readonly suggested: unknown; readonly finishLook: () => void } => {
  const proposal = asRecord(loadFixture('import/proposal-bhc006.json'), []);
  const overNoFiles = { ...proposal, structure: { levels: [], freeSets: [] }, nodes: [], topSets: [], outside: [], unattached: [] };
  let stored = asRecord(loadFixture('import/import-draft.json'), []);
  let scanned = looked;
  let finishLook = (): void => undefined;
  const look = new Promise<void>((resolve) => {
    finishLook = resolve;
  });
  const saved: Record<string, unknown>[] = [];
  const sources = (): unknown[] => [
    { source: 's1', scanned: scanned ? '2026-10-21T09:00:00+00:00' : null, files: scanned ? 2189 : 0, sheetFiles: [], error: null },
  ];
  vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const { pathname } = requestUrl(input);
    if (pathname === `${PATH}/scan`) {
      await look;
      scanned = true;
      return jsonResponse({ sources: sources() });
    }
    if (pathname === `${PATH}/preview`) {
      const include = asRecord(JSON.parse(typeof init?.body === 'string' ? init.body : '{}'), [])['include'];
      if (!Array.isArray(include) || !include.includes('proposal')) {
        return jsonResponse({ sources: sources(), pattern: { groups: ['identifier'] } });
      }
      const now = scanned ? proposal : overNoFiles;
      const matchesPlan = canonical(now['structure']) === canonical(asRecord(stored['plan'], ['plan'])['structure']);
      return jsonResponse({ sources: sources(), pattern: { groups: ['identifier'] }, proposal: { ...now, matchesPlan } });
    }
    if (pathname === PATH) {
      if (init?.method === 'PUT') {
        const plan = asRecord(asRecord(JSON.parse(typeof init.body === 'string' ? init.body : '{}'), [])['plan'], ['plan']);
        saved.push(plan);
        stored = { ...stored, plan, revision: Number(stored['revision']) + 1 };
      }
      return jsonResponse(stored);
    }
    return jsonResponse({ errors: { error: `Unexpected request to ${pathname}` } }, { status: 404 });
  });
  return { saved, suggested: proposal['structure'], finishLook };
};

const open = async (): Promise<void> => {
  render(<ImportPage param="1" rest={['1', 'simple', 'structure']} />);
  await screen.findByRole('listbox', { name: 'Your archive' }, { timeout: 5000 });
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.location.hash = '';
});

describe('Use this structure', () => {
  it('waits for the first look at the files, then takes the suggestion made from them', async () => {
    const server = lookingServer(false);
    await open();
    expect(await screen.findByText('Looking at your files for the first time...')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Use this structure' })).toBeNull();

    await act(async () => {
      server.finishLook();
      await Promise.resolve();
    });
    fireEvent.click(await screen.findByRole('button', { name: 'Use this structure' }));
    await waitFor(() => {
      expect(server.saved).toHaveLength(1);
    });
    expect(canonical(server.saved[0]?.['structure'])).toBe(canonical(server.suggested));
    expect(await screen.findByText('In use. Your changes: 0.')).toBeInTheDocument();
  });

  it('says In use from the click on, not that the files changed', async () => {
    const server = lookingServer(true);
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Use this structure' }));
    expect(server.saved).toHaveLength(0);
    expect(screen.queryByText(CHANGED)).toBeNull();
    expect(screen.getByText('In use. Your changes: 0.')).toBeInTheDocument();
    await waitFor(() => {
      expect(server.saved).toHaveLength(1);
    });
    expect(canonical(server.saved[0]?.['structure'])).toBe(canonical(server.suggested));
  });
});
