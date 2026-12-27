/**
 * How the page editor loads: the option lists go out beside the site, a missing
 * site or page still names itself, whatever the option lists answer, and the
 * site's frame takes the page's title from the editor.
 */
import { act, render, screen, waitFor, within } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { isRecord, pageIdFromParam, siteIdFromParam } from '../src/api/parse';
import { SitePageEditor } from '../src/pages/sites/editor/shell';
import { SitesPage } from '../src/pages/sites/page';
import { loadFixture } from './loadFixture';
import { first, jsonResponse, listResponse, requestUrl, urlsFor } from './stub';

const SITE = '/api/sites/1';
const PAGE = '/api/site_pages/1';
const OTHER_PAGE = '/api/site_pages/2';
const OPTIONS = ['/api/site_pages', '/api/item_sets', '/api/romeka/classes/counts'] as const;

const answers = (): Record<string, () => Response> => ({
  [SITE]: () => jsonResponse(loadFixture('site-1.json')),
  [PAGE]: () => jsonResponse(loadFixture('site-page-1.json')),
  [OTHER_PAGE]: () => jsonResponse(loadFixture('site-page-2-private.json')),
  '/api/site_pages': () => listResponse([loadFixture('site-page-1.json')], 1),
  '/api/item_sets': () => listResponse(loadFixture('item-sets-page.json'), 2),
  '/api/romeka/classes/counts': () => jsonResponse({ classes: [] }),
  '/api/items': () => listResponse([], 0),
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

/** Moves one mounted site between its screens, as the router does. */
const openSite = async () => {
  const at = (...rest: readonly string[]) => <SitesPage param="1" rest={['1', ...rest]} />;
  const { rerender } = render(<Suspense fallback={null}>{at()}</Suspense>);
  const show = (...rest: readonly string[]): void => {
    rerender(<Suspense fallback={null}>{at(...rest)}</Suspense>);
  };
  const showHub = async (): Promise<void> => {
    show();
    await screen.findByRole('table');
  };
  await showHub();
  return { show, showHub };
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

  it.each(['1', 'new'])('reads the site and the option lists again for the next page, from pages/%s', async (from) => {
    const { fetchMock, release } = serve({}, []);
    release();
    const { show } = await openSite();
    show('pages', from);
    await waitFor(() => {
      expect(screen.queryByText('Loading page...')).toBeNull();
      expect(urlsFor(fetchMock, '/api/romeka/classes/counts')).toHaveLength(1);
    });
    const counts = (): readonly number[] => [SITE, ...OPTIONS].map((path) => urlsFor(fetchMock, path).length);
    const before = counts();

    show('pages', '2');
    expect(await screen.findByRole('heading', { level: 2, name: 'Draft' })).toBeInTheDocument();
    expect(counts()).toEqual(before.map((count) => count + 1));
  });
});

describe('the title over the page editor', () => {
  /** The frame's heading; the editor under it has headings of its own. */
  const heading = (): string | null => first(screen.getAllByRole('heading', { level: 2 })).textContent;

  it('comes from the page the editor reads, asked for once', async () => {
    const { fetchMock, release } = serve({}, []);
    release();
    const { show } = await openSite();
    show('pages', '1');

    expect(await screen.findByRole('listitem', { name: /Block 1: Text/ })).toBeInTheDocument();
    await waitFor(() => {
      expect(heading()).toBe('Welcome');
    });
    expect(within(screen.getByRole('navigation', { name: 'Breadcrumb' })).getByText('Welcome')).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(urlsFor(fetchMock, PAGE)).toHaveLength(1);
  });

  it('does not wait for a slow option list', async () => {
    const { release } = serve({}, ['/api/item_sets']);
    const { show } = await openSite();
    show('pages', '1');

    expect(await screen.findByRole('heading', { level: 2, name: 'Welcome' })).toBeInTheDocument();
    expect(screen.getByText('Loading page...')).toBeInTheDocument();
    release();
    expect(await screen.findByRole('listitem', { name: /Block 1: Text/ })).toBeInTheDocument();
  });

  it('is never the one from before a page was left', async () => {
    let title = 'Old title';
    const page = loadFixture('site-page-1.json');
    serve({ [PAGE]: () => jsonResponse({ ...(isRecord(page) ? page : {}), 'o:title': title }) }, []);
    const { show, showHub } = await openSite();
    show('pages', '1');
    expect(await screen.findByRole('heading', { level: 2, name: 'Old title' })).toBeInTheDocument();

    await showHub();
    title = 'New title';
    show('pages', '1');
    expect(heading()).toBe('Page 1');
    expect(await screen.findByRole('heading', { level: 2, name: 'New title' })).toBeInTheDocument();
  });

  it('is not taken by a page that answers after the next one', async () => {
    const { fetchMock, release } = serve({}, [PAGE]);
    const { show } = await openSite();
    show('pages', '1');
    await waitFor(() => {
      expect(urlsFor(fetchMock, PAGE)).not.toHaveLength(0);
    });
    show('pages', '2');
    expect(await screen.findByRole('heading', { level: 2, name: 'Draft' })).toBeInTheDocument();

    release();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(heading()).toBe('Draft');
  });

  it('is the page number when the page is missing', async () => {
    serve({ [PAGE]: refusal(404, 'Not here.') }, []);
    const { show } = await openSite();
    show('pages', '1');

    expect(await screen.findByRole('alert')).toHaveTextContent('Not here.');
    expect(heading()).toBe('Page 1');
  });
});
