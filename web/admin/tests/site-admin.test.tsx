/**
 * Site-admin page tests: navigation, resources, users and theme settings.
 *
 * Each page runs through the real client and parsers against a stubbed fetch,
 * so the method, URL and body a form sends are the bytes the server would get.
 */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { isRecord, isUnknownArray, parseUser } from '../src/api/parse';
import { setSession } from '../src/api/session';
import { parseHash } from '../src/app/router';
import { Shell } from '../src/app/shell';
import { SitesPage } from '../src/pages/sites/page';
import { siteSettingDrafts, siteSettingsWire } from '../src/pages/sites/siteSettingsSchema';
import { SITE_SETTINGS_REGISTRY } from '../src/pages/sites/siteSettingsRegistry';
import { tableFor } from '../src/i18n';
import { sites } from '../src/i18n/namespaces/sites';
import { LOCALES } from '../src/i18n/locale';
import { loadFixture } from './loadFixture';
import { first, installFetch, jsonResponse, listResponse, requestBody, requestsFor, signedIn } from './stub';

const site = (): unknown => loadFixture('site-admin.json');

const usersRoute = (url: URL): Response | null =>
  url.pathname === '/api/users' ? listResponse(loadFixture('users-page.json'), 2) : null;

const sitePagesRoute = (url: URL): Response | null =>
  url.pathname === '/api/site_pages'
    ? listResponse([loadFixture('site-page-1.json'), loadFixture('site-page-2-private.json')], 2)
    : null;

const notFound = (): Response =>
  jsonResponse({ errors: { error: 'unexpected' } }, { status: 404 });

describe('site section routing', () => {
  it('router_keeps_a_site_section_segment', () => {
    expect(parseHash('#/sites/1/theme')).toEqual({
      page: 'sites',
      param: '1',
      rest: ['1', 'theme'],
    });
  });

  it('shell_routes_a_site_section_url_to_its_editor', async () => {
    window.location.hash = '#/sites/1/resources';
    installFetch(signedIn((url) => {
      if (url.pathname === '/api/sites/1') {
        return jsonResponse(site());
      }
      if (url.pathname === '/api/item_sets') {
        return listResponse(loadFixture('item-sets-page.json'), 2);
      }
      if (url.pathname === '/api/items') {
        return listResponse(loadFixture('items-page.json'), 7);
      }
      return notFound();
    }));
    render(<Shell />);

    expect(await screen.findByText('Items on this site: 7')).toBeInTheDocument();
    window.location.hash = '';
  });
});

const pagePatch = (fetchMock: ReturnType<typeof installFetch>): Record<string, unknown>[] =>
  requestsFor(fetchMock, '/api/sites/1')
    .filter((request) => request.init?.method === 'PATCH')
    .map(requestBody);

/** The hub's count of the site's items: `/api/items?site_id=1`. */
const itemCountRoute =
  (count: number) =>
  (url: URL): Response | null =>
    url.pathname === '/api/items' ? listResponse([], count) : null;

const siteRoutes = (url: URL): Response | null =>
  url.pathname === '/api/sites/1'
    ? jsonResponse(site())
    : (sitePagesRoute(url) ?? itemCountRoute(7)(url));

describe('site hub', () => {
  it('hub_lists_each_page_with_its_visibility_homepage_and_menu_state', async () => {
    installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1']} />);

    const table = await screen.findByRole('table');
    const welcome = within(table).getByRole('row', { name: /Welcome/ });
    const draft = within(table).getByRole('row', { name: /Draft/ });
    expect(within(welcome).getByRole('link', { name: 'Welcome' })).toHaveAttribute(
      'href',
      '#/sites/1/pages/1',
    );
    expect(welcome).toHaveTextContent('Homepage');
    expect(welcome).toHaveTextContent('Public');
    expect(welcome).toHaveTextContent('In navigation');
    expect(within(welcome).queryByRole('button', { name: 'Set as homepage' })).toBeNull();
    expect(within(welcome).getByRole('link', { name: 'View' })).toHaveAttribute(
      'href',
      '/s/my-site/page/welcome',
    );
    expect(draft).toHaveTextContent('Private');
    expect(draft).not.toHaveTextContent('Homepage');
    expect(within(draft).getByRole('button', { name: 'Add to navigation' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Add page' })).toHaveAttribute(
      'href',
      '#/sites/1/pages/new',
    );
  });

  it('hub_says_how_many_blocks_of_a_page_are_not_written', async () => {
    const draftPage = loadFixture('site-page-2-private.json');
    const unwrittenPage = isRecord(draftPage)
      ? {
          ...draftPage,
          'o:block': [
            { 'o:layout': 'html', 'o:data': { html: '' }, 'o:layout_data': null, 'o:attachment': [] },
            { 'o:layout': 'html', 'o:data': { html: '<p><br></p>' }, 'o:layout_data': null, 'o:attachment': [] },
            { 'o:layout': 'html', 'o:data': { html: '<p>Kept</p>' }, 'o:layout_data': null, 'o:attachment': [] },
          ],
        }
      : draftPage;
    installFetch(
      (url) =>
        (url.pathname === '/api/site_pages'
          ? listResponse([loadFixture('site-page-1.json'), unwrittenPage], 2)
          : null) ??
        siteRoutes(url) ??
        notFound(),
    );
    render(<SitesPage param="1" rest={['1']} />);

    const table = await screen.findByRole('table');
    expect(within(table).getByRole('row', { name: /Draft/ })).toHaveTextContent('2 blocks not written');
    expect(within(table).getByRole('row', { name: /Welcome/ })).not.toHaveTextContent('not written');
  });

  it('hub_counts_the_sites_items_and_links_an_empty_site_to_its_items_tab', async () => {
    installFetch((url) => siteRoutes(url) ?? notFound());
    const { unmount } = render(<SitesPage param="1" rest={['1']} />);
    expect(await screen.findByRole('link', { name: '7 items' })).toHaveAttribute(
      'href',
      '#/sites/1/resources',
    );
    unmount();

    installFetch(
      (url) =>
        (url.pathname === '/api/sites/1' ? jsonResponse(site()) : null) ??
        sitePagesRoute(url) ??
        itemCountRoute(0)(url) ??
        notFound(),
    );
    render(<SitesPage param="1" rest={['1']} />);
    expect(await screen.findByRole('link', { name: 'No items yet' })).toHaveAttribute(
      'href',
      '#/sites/1/resources',
    );
  });

  it('hub_sets_the_homepage_and_adds_a_page_to_the_menu_with_one_member_each', async () => {
    const fetchMock = installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1']} />);

    const draft = await screen.findByRole('row', { name: /Draft/ });
    fireEvent.click(within(draft).getByRole('button', { name: 'Set as homepage' }));
    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    fireEvent.click(within(draft).getByRole('button', { name: 'Add to navigation' }));
    await screen.findByText('Saving...');
    expect(await screen.findByText('Saved.')).toBeInTheDocument();

    expect(pagePatch(fetchMock)).toEqual([
      { 'o:homepage': { 'o:id': 2 } },
      {
        'o:navigation': [
          { type: 'browse', data: { label: 'Browse', query: '' }, links: [] },
          { type: 'page', data: { id: 1, label: 'Welcome' }, links: [] },
          { type: 'page', data: { id: 2, label: null }, links: [] },
        ],
      },
    ]);
  });

  it('hub_clears_an_explicit_homepage_with_one_null_member_and_follows_the_menu', async () => {
    const stored = site();
    if (!isRecord(stored)) {
      throw new Error('the site fixture is not an object');
    }
    const named = { ...stored, 'o:homepage': { '@id': 'http://localhost/api/site_pages/2', 'o:id': 2 } };
    const followsMenu = { ...stored, 'o:homepage': null };
    const fetchMock = installFetch((url, init) => {
      if (url.pathname === '/api/sites/1') {
        return jsonResponse(init?.method === 'PATCH' ? followsMenu : named);
      }
      return sitePagesRoute(url) ?? itemCountRoute(7)(url) ?? notFound();
    });
    render(<SitesPage param="1" rest={['1']} />);

    const draft = await screen.findByRole('row', { name: /Draft/ });
    const welcome = screen.getByRole('row', { name: /Welcome/ });
    expect(draft).toHaveTextContent('Homepage');
    expect(within(welcome).queryByRole('button', { name: 'Use the first menu page' })).toBeNull();
    fireEvent.click(within(draft).getByRole('button', { name: 'Use the first menu page' }));
    expect(await screen.findByText('Saved.')).toBeInTheDocument();

    expect(pagePatch(fetchMock)).toEqual([{ 'o:homepage': null }]);
    expect(draft).not.toHaveTextContent('Homepage');
    expect(welcome).toHaveTextContent('Homepage');
    expect(screen.queryByRole('button', { name: 'Use the first menu page' })).toBeNull();
  });

  it('every_site_screen_shares_one_breadcrumb_heading_and_tab_bar', async () => {
    installFetch((url) => siteRoutes(url) ?? notFound());
    const { rerender } = render(<SitesPage param="1" rest={['1']} />);

    const crumbs = await screen.findByRole('navigation', { name: 'Breadcrumb' });
    expect(within(crumbs).getByRole('link', { name: 'Sites' })).toHaveAttribute('href', '#/sites');
    expect(await within(crumbs).findByText('My Site')).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('heading', { level: 2, name: 'My Site' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'View site' })).toHaveAttribute('href', '/s/my-site');
    const tabs = screen.getByRole('navigation', { name: 'Site sections' });
    expect(within(tabs).getByRole('link', { name: 'Pages' })).toHaveAttribute(
      'aria-current',
      'page',
    );

    rerender(<SitesPage param="1" rest={['1', 'navigation']} />);
    expect(await within(crumbs).findByRole('link', { name: 'My Site' })).toHaveAttribute(
      'href',
      '#/sites/1',
    );
    expect(within(crumbs).getByText('Navigation')).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('heading', { level: 2, name: 'Navigation' })).toBeInTheDocument();
    expect(within(tabs).getByRole('link', { name: 'Navigation' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(within(tabs).getByRole('link', { name: 'Pages' })).not.toHaveAttribute('aria-current');
    expect(within(tabs).getByRole('link', { name: 'Site settings' })).toHaveAttribute(
      'href',
      '#/sites/1/settings',
    );
  });
});

describe('the frame and the screen of a site', () => {
  // A screen's module loads after the frame on its first visit, so the second visit is the one counted.
  it.each(['', 'navigation', 'resources', 'users', 'theme', 'settings'])(
    'ask for the site once between them (%s)',
    async (segment) => {
      const fetchMock = installFetch((url) => siteRoutes(url) ?? usersRoute(url) ?? listResponse([], 0));
      const open = async (): Promise<() => void> => {
        const { unmount } = render(<SitesPage param="1" rest={segment === '' ? ['1'] : ['1', segment]} />);
        await screen.findByText('Loading site...');
        await waitFor(() => {
          expect(screen.queryByText('Loading site...')).not.toBeInTheDocument();
        });
        return unmount;
      };
      (await open())();
      fetchMock.mockClear();
      const leave = await open();
      expect(requestsFor(fetchMock, '/api/sites/1')).toHaveLength(1);
      leave();
    },
  );
});

describe('site navigation', () => {
  const tree = (): HTMLElement => screen.getByRole('list', { name: 'Menu links' });

  it('navigation_editor_patches_the_tree_it_builds', async () => {
    const fetchMock = installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    expect(await screen.findByRole('button', { name: 'Move Browse' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Move Welcome' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Add link' }));
    // A new link opens with its controls, as a page link until its type changes.
    fireEvent.change(screen.getByLabelText('Link type'), { target: { value: 'url' } });
    fireEvent.change(screen.getByLabelText('URL'), { target: { value: 'https://example.org' } });
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: 'Example' } });
    expect(screen.getByText('Unsaved changes')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    expect(pagePatch(fetchMock)).toEqual([
      {
        'o:navigation': [
          { type: 'browse', data: { label: 'Browse', query: '' }, links: [] },
          { type: 'page', data: { id: 1, label: 'Welcome' }, links: [] },
          {
            type: 'url',
            data: { label: 'Example', url: 'https://example.org', target_blank: false },
            links: [],
          },
        ],
      },
    ]);
    expect(screen.queryByText('Unsaved changes')).toBeNull();
  });

  it('navigation_editor_nests_a_link_by_keyboard_and_escape_puts_it_back', async () => {
    const fetchMock = installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    const handle = await screen.findByRole('button', { name: 'Move Welcome' });
    fireEvent.click(handle);
    expect(handle).toHaveAttribute('aria-pressed', 'true');
    fireEvent.keyDown(handle, { key: 'ArrowUp' });
    expect(screen.getByText('Welcome: position 1 of 2, level 1.')).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('button', { name: 'Move Welcome' }), { key: 'Escape' });
    expect(within(tree()).getAllByRole('button', { name: /^Move / }).map((b) => b.getAttribute('aria-label'))).toEqual([
      'Move Browse',
      'Move Welcome',
    ]);

    fireEvent.click(screen.getByRole('button', { name: 'Move Welcome' }));
    fireEvent.keyDown(screen.getByRole('button', { name: 'Move Welcome' }), { key: 'ArrowRight' });
    expect(screen.getByText('Welcome: position 1 of 1, level 2.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Move Welcome' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    expect(pagePatch(fetchMock)).toEqual([
      {
        'o:navigation': [
          {
            type: 'browse',
            data: { label: 'Browse', query: '' },
            links: [{ type: 'page', data: { id: 1, label: 'Welcome' }, links: [] }],
          },
        ],
      },
    ]);
  });

  it('the_menu_preview_shows_the_labels_the_public_menu_falls_back_to', async () => {
    installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    await screen.findByRole('button', { name: 'Move Welcome' });
    fireEvent.click(screen.getByRole('button', { name: 'Edit Welcome' }));
    fireEvent.change(screen.getByLabelText('Label'), { target: { value: '' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add link' }));
    fireEvent.change(screen.getByLabelText('Page'), { target: { value: '2' } });

    const preview = screen.getByRole('complementary', { name: 'Menu preview' });
    expect(within(preview).getAllByRole('listitem').map((item) => item.textContent)).toEqual([
      'Browse',
      'Welcome',
      'Draft',
    ]);
  });

  it('navigation_editor_rejects_a_nested_url_link_with_no_target', async () => {
    const fetchMock = installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Add child link to Browse' }));
    fireEvent.change(screen.getByLabelText('Link type'), { target: { value: 'url' } });
    expect(within(tree()).getByText('Needs a URL')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Some links are not complete. Fix the marked links, then save.',
    );
    expect(pagePatch(fetchMock)).toHaveLength(0);
  });

  it('navigation_editor_names_a_missing_label_not_a_missing_target', async () => {
    installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Add link' }));
    fireEvent.change(screen.getByLabelText('Link type'), { target: { value: 'url' } });
    fireEvent.change(screen.getByLabelText('URL'), { target: { value: 'https://example.org' } });

    expect(within(tree()).getByText('Needs a label')).toBeInTheDocument();
    expect(within(tree()).queryByText('Needs a URL')).toBeNull();
  });

  it('navigation_editor_refuses_a_second_link_to_the_same_page_before_the_server_does', async () => {
    const fetchMock = installFetch((url) => siteRoutes(url) ?? notFound());
    render(<SitesPage param="1" rest={['1', 'navigation']} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Add link' }));
    fireEvent.change(screen.getByLabelText('Page'), { target: { value: '1' } });
    expect(within(tree()).getByText('Page already in the menu')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Some links are not complete. Fix the marked links, then save.',
    );
    expect(pagePatch(fetchMock)).toHaveLength(0);
  });
});

describe('site items', () => {
  const siteItemsRoutes =
    (dryRun: Record<string, unknown>) =>
    (url: URL, init?: RequestInit): Response | null => {
      if (url.pathname === '/api/sites/1/items') {
        const raw = init?.body;
        const body: unknown = typeof raw === 'string' ? JSON.parse(raw) : null;
        return jsonResponse(
          isRecord(body) && body['dry_run'] === true
            ? dryRun
            : { ...dryRun, total: 9 },
        );
      }
      if (url.pathname === '/api/sites/1') {
        return jsonResponse(site());
      }
      if (url.pathname === '/api/item_sets') {
        return listResponse(loadFixture('item-sets-page.json'), 2);
      }
      if (url.pathname === '/api/items') {
        return listResponse(loadFixture('items-page.json'), 7);
      }
      if (url.pathname === '/api/resource_classes') {
        return listResponse([], 0);
      }
      return null;
    };
  const itemChanges = (fetchMock: ReturnType<typeof installFetch>): Record<string, unknown>[] =>
    requestsFor(fetchMock, '/api/sites/1/items').map(requestBody);

  const addBodies = (fetchMock: ReturnType<typeof installFetch>): Record<string, unknown>[] =>
    itemChanges(fetchMock).filter((body) => body['dry_run'] === false);

  it('the search tab adds what it matches once and leaves the pool alone', async () => {
    const fetchMock = installFetch(
      (url, init) =>
        siteItemsRoutes({ matched: 3, added: 2, removed: 0, total: 9 })(url, init) ?? notFound(),
    );
    render(<SitesPage param="1" rest={['1', 'resources']} />);

    expect(await screen.findByText('Items on this site: 7')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('tab', { name: 'By search' }));
    const search = screen.getByRole('group', { name: 'Search for items' });
    // The search selects a set of items, so it offers no sort.
    expect(within(search).queryByLabelText('Sort by')).not.toBeInTheDocument();
    fireEvent.change(within(search).getByLabelText('Full-text search'), {
      target: { value: 'fish' },
    });
    expect(await screen.findByText('3 items match, 2 not on this site yet.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Add items (2)' }));

    expect(await screen.findByText('Items added: 2.')).toBeInTheDocument();
    expect(pagePatch(fetchMock)).toEqual([]);
    expect(addBodies(fetchMock)).toEqual([
      { action: 'add', query: { fulltext_search: 'fish' }, dry_run: false },
    ]);
  });

  it('the picker adds picked items and sets, and the sets become the pool', async () => {
    const fetchMock = installFetch(
      (url, init) =>
        siteItemsRoutes({ matched: 5, added: 4, removed: 0, total: 11 })(url, init) ?? notFound(),
    );
    render(<SitesPage param="1" rest={['1', 'resources']} />);

    fireEvent.click(await screen.findByRole('option', { name: 'Fixture Item One' }));
    fireEvent.click(
      await screen.findByRole('button', { name: 'Pick the whole set Featured photographs' }),
    );
    expect(await screen.findByText('5 picked, 4 not on this site yet.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Add items (4)' }));

    expect(await screen.findByText('Items added: 4.')).toBeInTheDocument();
    expect(pagePatch(fetchMock)).toEqual([
      {
        // The stored set (2) keeps its place; the picked one appends, and the
        // pool is written from both.
        'o:site_item_set': [{ 'o:item_set': { 'o:id': 2 } }, { 'o:item_set': { 'o:id': 1 } }],
        'o:item_pool': { item_set_id: ['2', '1'] },
      },
    ]);
    expect(addBodies(fetchMock)).toEqual([
      { action: 'add', items: [12], item_sets: [1], dry_run: false },
    ]);
  });

  it('replace names how many items leave before it replaces the membership', async () => {
    const fetchMock = installFetch(
      (url, init) =>
        siteItemsRoutes({ matched: 1, added: 0, removed: 6, total: 1 })(url, init) ?? notFound(),
    );
    render(<SitesPage param="1" rest={['1', 'resources']} />);

    fireEvent.click(await screen.findByRole('option', { name: 'Fixture Item One' }));
    expect(await screen.findByText('1 picked, 0 not on this site yet.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Replace with these' }));
    expect(
      await screen.findByText(
        'Replace the site\u2019s items with these 1? Items that leave the site: 6. Items that join: 0.',
      ),
    ).toBeInTheDocument();
    expect(addBodies(fetchMock)).toEqual([]);
    fireEvent.click(screen.getByRole('button', { name: 'Replace the items' }));

    expect(await screen.findByText('Replaced. Items on this site: 9.')).toBeInTheDocument();
    // No set is left, so the same write turns sync off.
    expect(pagePatch(fetchMock)).toEqual([
      { 'o:site_item_set': [], 'o:item_pool': [], 'o:assign_new_items': false },
    ]);
    expect(addBodies(fetchMock)).toEqual([
      { action: 'replace', items: [12], item_sets: [], dry_run: false },
    ]);
  });

  it('the sync switch cannot be turned on while the pool would let every new item join', async () => {
    installFetch(
      (url, init) =>
        siteItemsRoutes({ matched: 0, added: 0, removed: 0, total: 7 })(url, init) ?? notFound(),
    );
    render(<SitesPage param="1" rest={['1', 'resources']} />);

    const sync = await screen.findByRole('switch', { name: 'Keep this site in sync' });
    expect(sync).toBeDisabled();
    expect(sync).toHaveAccessibleDescription('Pick an item set to keep this site in sync with it.');
  });

  it('the sync switch stores assign_new_items and says what turning it on does', async () => {
    const raw = site();
    const withSet = { ...(isRecord(raw) ? raw : {}), 'o:item_pool': { item_set_id: ['2'] } };
    const fetchMock = installFetch((url, init) =>
      url.pathname === '/api/sites/1' && init?.method !== 'PATCH'
        ? jsonResponse(withSet)
        : (siteItemsRoutes({ matched: 0, added: 0, removed: 0, total: 7 })(url, init) ?? notFound()),
    );
    render(<SitesPage param="1" rest={['1', 'resources']} />);

    const sync = await screen.findByRole('switch', { name: 'Keep this site in sync' });
    expect(sync).toBeEnabled();
    expect(sync).toHaveAccessibleDescription(/^Off\. Turn it on and an item created in one of this site/);
    fireEvent.click(sync);
    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    expect(pagePatch(fetchMock)).toEqual([{ 'o:assign_new_items': true }]);
  });
});

const propertiesRoute = (url: URL): Response | null =>
  url.pathname === '/api/properties' ? listResponse(loadFixture('properties-page.json'), 2) : null;

/** The settings page against a site whose stored map is `stored`. */
const renderSettings = (
  stored: Readonly<Record<string, unknown>> = {},
): ReturnType<typeof installFetch> => {
  const raw = site();
  const base = isRecord(raw) ? raw : {};
  const current = isRecord(base['o:site_settings']) ? base['o:site_settings'] : {};
  const document = { ...base, 'o:site_settings': { ...current, ...stored } };
  const fetchMock = installFetch((url) => {
    if (url.pathname === '/api/sites/1') {
      return jsonResponse(document);
    }
    return usersRoute(url) ?? propertiesRoute(url) ?? notFound();
  });
  render(<SitesPage param="1" rest={['1', 'settings']} />);
  return fetchMock;
};

const savedSettings = async (
  fetchMock: ReturnType<typeof installFetch>,
): Promise<Record<string, unknown>> => {
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect(await screen.findByText('Saved.')).toBeInTheDocument();
  const body = first(pagePatch(fetchMock));
  const settings = body['o:site_settings'];
  if (!isRecord(settings)) {
    throw new Error('the save sent no o:site_settings map');
  }
  return settings;
};

/** The keys no renderer reads (no accessor caller outside `settings.rs`). */
const UNREAD_KEYS = {
  show_value_annotations: 'expanded',
  item_media_embed: true,
  vocabulary_scope: 'cross-site',
  search_apply_templates: [3, 4],
  search_restrict_templates: true,
} as const;

describe('site settings', () => {
  it('every_visible_setting_has_a_label_help_and_group_in_every_locale', async () => {
    expect(SITE_SETTINGS_REGISTRY.settings.length).toBeGreaterThan(0);
    // The setting labels live in the `sites` namespace.
    const catalogues = await Promise.all(LOCALES.map(async (locale) => tableFor(sites, locale)));
    for (const spec of SITE_SETTINGS_REGISTRY.settings) {
      for (const catalogue of catalogues) {
        expect(catalogue[spec.labelKey].trim(), spec.key).not.toBe('');
        // A help line is a sentence: Hindi, Marathi and Nepali close one with the danda.
        expect(catalogue[spec.helpKey].trim(), spec.key).toMatch(/[.।]$/);
      }
      expect(spec.group, spec.key).toBeTruthy();
    }
  });

  it('the_form_shows_six_groups_with_advanced_collapsed_and_no_unread_setting', async () => {
    renderSettings();
    await screen.findByLabelText('Name in the browser tab');
    for (const legend of ['Browsing', 'Search', 'Item and media pages', 'Language']) {
      expect(screen.getByRole('group', { name: legend })).toBeInTheDocument();
    }
    expect(screen.getByRole('group', { name: 'Navigation and chrome' })).toBeInTheDocument();
    const advanced = screen.getByText('Advanced').closest('details');
    expect(advanced).not.toBeNull();
    expect(advanced?.open).toBe(false);
    expect(screen.getByLabelText('Title shown in lists')).toHaveAccessibleDescription(
      "Which field to show as each item's title on browse pages. Usually Title.",
    );
    for (const key of Object.keys(UNREAD_KEYS)) {
      expect(document.getElementById(`site-setting-${key}`)).toBeNull();
    }
  });

  it('a_save_leaves_the_unread_settings_out_so_their_rows_stay', async () => {
    const fetchMock = renderSettings(UNREAD_KEYS);
    fireEvent.change(await screen.findByLabelText('Name in the browser tab'), {
      target: { value: 'Archive' },
    });
    const settings = await savedSettings(fetchMock);
    expect(settings['installation_title']).toBe('Archive');
    for (const key of Object.keys(UNREAD_KEYS)) {
      expect(settings).not.toHaveProperty(key);
    }
  });

  it('the_browse_title_is_picked_from_the_properties_and_stored_as_its_term', async () => {
    const fetchMock = renderSettings({ browse_body_property_term: 'foaf:name' });
    const heading = await screen.findByLabelText('Title shown in lists');
    expect(within(heading).getByRole('option', { name: 'Title (dcterms:title)' })).toBeInTheDocument();
    // A stored term the property list lacks stays selected instead of vanishing.
    expect(screen.getByLabelText('Text shown under each title')).toHaveValue('foaf:name');
    const [search] = screen.getAllByRole('searchbox', { name: 'Search fields' });
    if (search === undefined) {
      throw new Error('the browse title picker has no search box');
    }
    fireEvent.change(search, { target: { value: 'desc' } });
    expect(within(heading).queryByRole('option', { name: 'Title (dcterms:title)' })).toBeNull();
    fireEvent.change(heading, { target: { value: 'dcterms:description' } });
    const settings = await savedSettings(fetchMock);
    expect(settings['browse_heading_property_term']).toBe('dcterms:description');
    expect(settings['browse_body_property_term']).toBe('foaf:name');
  });

  it('the_sort_choices_read_as_words', async () => {
    renderSettings();
    const by = await screen.findByLabelText('Sort by');
    const order = screen.getByLabelText('Sort order');
    expect(within(order).getByRole('option', { name: 'Newest first' })).toBeInTheDocument();
    fireEvent.change(by, { target: { value: 'title' } });
    expect(within(by).getByRole('option', { name: 'Title' })).toBeInTheDocument();
    expect(within(order).getByRole('option', { name: 'A to Z' })).toBeInTheDocument();
  });

  it('site_settings_patch_the_map_with_the_schema_defaults_filled_in', async () => {
    const fetchMock = renderSettings();

    const title = await screen.findByLabelText('Name in the browser tab');
    expect(title).toHaveValue('Library');
    expect(screen.getByLabelText('Previous and next page links')).not.toBeChecked();
    fireEvent.change(title, { target: { value: 'Archive' } });
    fireEvent.click(screen.getByLabelText('Previous and next page links'));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));

    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    const patch = first(
      requestsFor(fetchMock, '/api/sites/1').filter(
        (request) => request.init?.method === 'PATCH',
      ),
    );
    const body = requestBody(patch);
    expect(body).not.toHaveProperty('o:theme_settings');
    expect(body['o:site_settings']).toMatchObject({
      installation_title: 'Archive',
      locale: 'en',
      attachment_link_type: 'item',
      show_page_pagination: true,
    });
  });

  it('site_schema_defaults_are_the_accessor_defaults', () => {
    const drafts = siteSettingDrafts(SITE_SETTINGS_REGISTRY, {});
    expect(drafts['installation_title']).toBe('Romeka S');
    expect(drafts['locale']).toBe('en');
    expect(drafts['show_page_pagination']).toBe(true);
    // An unset default renders an empty control and stores null.
    expect(drafts['subnav_display']).toBe('');
    expect(siteSettingsWire(SITE_SETTINGS_REGISTRY, drafts)['subnav_display']).toBeNull();
    const stored = siteSettingDrafts(SITE_SETTINGS_REGISTRY, { installation_title: 'Library' });
    expect(stored['installation_title']).toBe('Library');
  });
});

/**
 * Upstream's site form has no owner select; `SiteAdapter::hydrate` runs
 * `hydrateOwner`, which lets only the two admin roles change an owner. The
 * port offers the select to them alone, and a save by anyone else sends the
 * stored owner, which is no change.
 */
describe('site owner select', () => {
  /** User 3, who owns the fixture site, signed in with `role`. */
  const signIn = (role: string): void => {
    const users = loadFixture('users-page.json');
    if (!isUnknownArray(users) || !isRecord(users[0])) {
      throw new Error('expected a users page');
    }
    setSession(parseUser({ ...users[0], 'o:role': role }));
  };

  it('site_info_offers_the_owner_to_an_admin', async () => {
    signIn('global_admin');
    try {
      renderSettings();
      expect(await screen.findByRole('combobox', { name: 'Owner' })).toHaveValue('3');
    } finally {
      setSession(null);
    }
  });

  it('site_info_hides_the_owner_from_an_editor_and_keeps_the_stored_one', async () => {
    signIn('editor');
    try {
      const fetchMock = renderSettings();
      await screen.findByLabelText('Name in the browser tab');
      expect(screen.queryByRole('combobox', { name: 'Owner' })).toBeNull();
      fireEvent.click(screen.getByRole('button', { name: 'Save' }));
      expect(await screen.findByText('Saved.')).toBeInTheDocument();
      expect(first(pagePatch(fetchMock))['o:owner']).toEqual({ 'o:id': 3 });
    } finally {
      setSession(null);
    }
  });
});
