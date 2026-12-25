/**
 * How the page editor loads: the option lists go out beside the site, and a
 * missing site or page still names itself, whatever the option lists answer.
 */
import { act, render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { pageIdFromParam, siteIdFromParam } from '../src/api/parse';
import { SitePageEditor } from '../src/pages/sites/editor/shell';
import { loadFixture } from './loadFixture';
import { jsonResponse, listResponse, requestUrl, urlsFor } from './stub';

const SITE = '/api/sites/1';
const PAGE = '/api/site_pages/1';
const OPTIONS = ['/api/site_pages', '/api/item_sets', '/api/romeka/classes/counts'] as const;

const answers = (): Record<string, () => Response> => ({
  [SITE]: () => jsonResponse(loadFixture('site-1.json')),
  [PAGE]: () => jsonResponse(loadFixture('site-page-1.json')),
  '/api/site_pages': () => listResponse([loadFixture('site-page-1.json')], 1),
  '/api/item_sets': () => listResponse(loadFixture('item-sets-page.json'), 2),
  '/api/romeka/classes/counts': () => jsonResponse({ classes: [] }),
});

const refusal = (status: number, message: string) => (): Response =>
  jsonResponse({ errors: { error: message } }, { status });

/** Answers each path from `overrides` first; the paths in `held` wait for `release`. */
const serve = (overrides: Record<string, () => Response>, held: readonly string[]) => {
  const responses = { ...answers(), ...overrides };
  let release = (): void => undefined;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const fetchMock = vi.fn<typeof fetch>(async (input) => {
    const { pathname } = requestUrl(input);
    if (held.includes(pathname)) {
      await gate;
    }
    return (responses[pathname] ?? refusal(404, `Unexpected request to ${pathname}`))();
  });
  vi.stubGlobal('fetch', fetchMock);
  return { fetchMock, release };
};

const openEditor = (): void => {
  const siteId = siteIdFromParam('1');
  const pageId = pageIdFromParam('1');
  if (siteId === null || pageId === null) {
    throw new Error('expected the ids to parse');
  }
  render(
    <Suspense fallback={null}>
      <SitePageEditor siteId={siteId} pageId={pageId} />
    </Suspense>,
  );
};

describe('loading the page editor', () => {
  it('asks for the option lists without waiting for the site', async () => {
    const { fetchMock, release } = serve({}, [SITE]);
    openEditor();

    await waitFor(() => {
      expect(urlsFor(fetchMock, SITE)).toHaveLength(1);
    });
    for (const path of OPTIONS) {
      expect(urlsFor(fetchMock, path)).toHaveLength(1);
    }

    release();
    expect(await screen.findByRole('listitem', { name: /Block 1: Text/ })).toBeInTheDocument();
  });

  it.each([
    ['site', SITE],
    ['page', PAGE],
  ])('names the missing %s when the option lists fail first', async (_name, missing) => {
    const refused = Object.fromEntries(OPTIONS.map((path) => [path, refusal(500, 'The lists failed.')]));
    const { fetchMock, release } = serve({ ...refused, [missing]: refusal(404, 'Not here.') }, [missing]);
    openEditor();

    await waitFor(() => {
      expect(urlsFor(fetchMock, missing)).toHaveLength(1);
    });
    // Let every option list answer before the missing one does.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(screen.queryByRole('alert')).toBeNull();

    release();
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Not here.');
    expect(alert).not.toHaveTextContent('The lists failed.');
  });

  it('shows an option list failure when the site and the page are there', async () => {
    serve({ '/api/item_sets': refusal(500, 'The lists failed.') }, []);
    openEditor();

    expect(await screen.findByRole('alert')).toHaveTextContent('The lists failed.');
  });
});
