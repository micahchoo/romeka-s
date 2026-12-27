/**
 * A save of a record that was saved since the form opened. Every form sends the
 * revision it opened with; a refusal keeps what was typed, says who saved, and
 * offers the saved version and a save over it.
 */
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { isRecord, isUnknownArray, parseUser } from '../src/api/parse';
import { setSession } from '../src/api/session';
import { ItemsPage } from '../src/pages/items/page';
import { SitesPage } from '../src/pages/sites/page';
import { classRoutes } from './class-routes';
import { loadFixture } from './loadFixture';
import { first, installFetch, jsonResponse, listResponse, requestBody, requestsFor } from './stub';
import type { Handler } from './stub';

const REVISION = 'romeka_revision';
const REPLACES = 'romeka_replaces';
const OPENED = '3@2024-01-02T10:00:00';
const THEIRS = '4@2024-01-02T11:00:00';

const record = (name: string, members: Record<string, unknown> = {}): Record<string, unknown> => {
  const fixture = loadFixture(name);
  if (!isRecord(fixture)) {
    throw new Error(`expected ${name} to hold a record`);
  }
  return { ...fixture, [REVISION]: OPENED, ...members };
};

const refusal = (user: Record<string, unknown> | null): Response =>
  jsonResponse(
    {
      errors: {
        error: 'This was changed after you opened it. Nothing was saved.',
        'o:modified': {
          '@value': '2024-01-02T11:00:00+00:00',
          '@type': 'http://www.w3.org/2001/XMLSchema#dateTime',
        },
        'o:user': user,
        [REVISION]: THEIRS,
      },
    },
    { status: 409 },
  );

const ANA = { 'o:id': 2, 'o:name': 'Ana' };

/** Refuses a save that does not replace the stored state, as the server does. */
const store = (
  opened: Record<string, unknown>,
  by: Record<string, unknown> | null = ANA,
): Handler => {
  let stored = { ...opened, [REVISION]: THEIRS };
  let refused = false;
  let saves = 4;
  return (url, init) => {
    if (init?.method !== 'PUT' && init?.method !== 'PATCH') {
      return jsonResponse(refused ? stored : opened);
    }
    if (requestBody({ url, init })[REPLACES] !== stored[REVISION]) {
      refused = true;
      return refusal(by);
    }
    saves += 1;
    stored = { ...stored, [REVISION]: `${String(saves)}@2024-01-02T12:00:00` };
    return jsonResponse(stored);
  };
};

const lists: Readonly<Record<string, Handler>> = {
  '/api/users': () => listResponse(loadFixture('users-page.json'), 2),
  ...classRoutes,
  '/api/resource_templates': () => jsonResponse(loadFixture('resource-templates-page.json')),
  '/api/properties': () => jsonResponse(loadFixture('properties-page.json')),
  '/api/item_sets': () => jsonResponse(loadFixture('item-sets-page.json')),
  '/api/data_types': () => jsonResponse(loadFixture('data-types-page.json')),
  '/api/sites': () => jsonResponse(loadFixture('sites-page.json')),
  '/api/media': () => listResponse([], 0),
  '/api/site_pages': () => listResponse([], 0),
  '/api/items': () => listResponse([], 7),
};

const serve = (routes: Readonly<Record<string, Handler>>): ReturnType<typeof installFetch> =>
  installFetch((url, init) => {
    const handler = routes[url.pathname] ?? lists[url.pathname];
    return handler === undefined
      ? jsonResponse({ errors: { error: `unexpected ${url.pathname}` } }, { status: 404 })
      : handler(url, init);
  });

/** What each save of `path` said it replaces. */
const replaced = (fetchMock: ReturnType<typeof installFetch>, path: string): unknown[] =>
  requestsFor(fetchMock, path)
    .filter((request) => request.init?.method === 'PUT' || request.init?.method === 'PATCH')
    .map((request) => requestBody(request)[REPLACES]);

const notice = async (): Promise<HTMLElement> => {

  const button = await screen.findByRole('button', { name: 'Save mine over it' });
  const alert = button.closest<HTMLElement>('[role="alert"]');
  if (alert === null) {
    throw new Error('expected the notice to be an alert');
  }
  return alert;
};

const save = (): void => {
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
};

const signInAs = (id: number): void => {
  const users = loadFixture('users-page.json');
  const user = isUnknownArray(users) ? users[0] : null;
  act(() => {
    setSession(parseUser(isRecord(user) ? { ...user, 'o:id': id } : user));
  });
};

afterEach(() => {
  act(() => {
    setSession(null);
  });
  window.location.hash = '';
});

describe('an item saved since its form opened', () => {
  const openForm = async (): Promise<HTMLElement> => {
    window.location.hash = '#/items/1';
    render(<ItemsPage param="1" />);
    fireEvent.click(await screen.findByText('Edit this item'));
    return screen.findByRole('textbox', { name: 'Title' });
  };

  it('keeps what was typed, says who saved, and saves over it only when told to', async () => {
    const fetchMock = serve({ '/api/items/1': store(record('item-1.json')) });
    const title = await openForm();
    fireEvent.change(title, { target: { value: 'Mine' } });
    save();

    const alert = await notice();
    expect(alert).toHaveTextContent('Ana saved this on Jan 2, 2024, 11:00 AM, after you opened it.');
    expect(alert).toHaveTextContent('Your changes are not saved yet. They are still in this form.');
    expect(title).toHaveValue('Mine');
    const link = within(alert).getByRole('link', { name: 'See the saved version in a new tab' });
    expect(link).toHaveAttribute('href', '#/items/1');
    expect(link).toHaveAttribute('target', '_blank');

    // The plain button asks again: only the button that names it saves over the other version.
    save();
    await waitFor(() => {
      expect(replaced(fetchMock, '/api/items/1')).toEqual([OPENED, OPENED]);
    });
    fireEvent.change(title, { target: { value: 'Mine, longer' } });
    fireEvent.click(within(await notice()).getByRole('button', { name: 'Save mine over it' }));

    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Save mine over it' })).toBeNull();
    });
    const puts = requestsFor(fetchMock, '/api/items/1').filter((one) => one.init?.method === 'PUT');
    const last = requestBody(first(puts.slice(-1)));
    expect(last[REPLACES]).toBe(THEIRS);
    expect(last['dcterms:title']).toMatchObject([{ '@value': 'Mine, longer' }]);
  });

  it('says that you saved it yourself in another window', async () => {
    serve({ '/api/items/1': store(record('item-1.json')) });
    signInAs(2);
    await openForm();
    save();
    expect(await notice()).toHaveTextContent('You saved this in another window on Jan 2, 2024, 11:00 AM');
  });

  it('names nobody when the server does not know who', async () => {
    serve({ '/api/items/1': store(record('item-1.json'), null) });
    await openForm();
    save();
    expect(await notice()).toHaveTextContent('This was changed on Jan 2, 2024, 11:00 AM, after you opened it.');
  });
});

describe('a site saved since its screen opened', () => {
  const SITE = '/api/sites/1';
  const TEMPLATE = { id: 't1', name: 'Old', description: '', layout: 'normal', layout_data: {}, blocks: [] };
  const siteWith = (templates: readonly unknown[]): Record<string, unknown> => {
    const settings = record('site-admin.json')['o:site_settings'];
    return record('site-admin.json', {
      'o:site_settings': { ...(isRecord(settings) ? settings : {}), romeka_page_templates: templates },
    });
  };

  it.each(['settings', 'navigation', 'users', 'theme'])('asks before the %s form saves over it', async (tab) => {
    const fetchMock = serve({ [SITE]: store(siteWith([])) });
    render(<SitesPage param="1" rest={['1', tab]} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Save' }));

    fireEvent.click(within(await notice()).getByRole('button', { name: 'Save mine over it' }));

    expect(await screen.findByText('Saved.')).toBeInTheDocument();
    save();
    await waitFor(() => {
      expect(replaced(fetchMock, SITE)).toEqual([OPENED, THEIRS, '5@2024-01-02T12:00:00']);
    });
  });

  it('renames one template in the list that is stored now, and asks nothing', async () => {
    const other = { ...TEMPLATE, id: 't2', name: 'Theirs' };
    let refused = false;
    let bodies: unknown[] = [];
    const fetchMock = serve({
      [SITE]: (url, init) => {
        if (init?.method !== 'PATCH') {
          return jsonResponse(
            refused ? { ...siteWith([TEMPLATE, other]), [REVISION]: THEIRS } : siteWith([TEMPLATE]),
          );
        }
        const body = requestBody({ url, init });
        if (body[REPLACES] !== THEIRS) {
          refused = true;
          return refusal(ANA);
        }
        bodies = [...bodies, body['o:site_settings']];
        return jsonResponse({ ...siteWith([]), ...body, [REVISION]: '5@2024-01-02T12:00:00' });
      },
    });
    render(<SitesPage param="1" rest={['1', 'settings']} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Manage templates' }));
    const manager = await screen.findByRole('dialog', { name: 'Page templates' });
    fireEvent.change(within(manager).getByLabelText('Template name'), { target: { value: 'New' } });
    fireEvent.click(within(manager).getByRole('button', { name: 'Rename' }));

    await within(manager).findByText('Saved.');
    expect(bodies).toEqual([{ romeka_page_templates: [{ ...TEMPLATE, name: 'New' }, other] }]);

    // The form behind the dialog still shows the older site, so its own save is refused.
    fireEvent.click(within(manager).getByRole('button', { name: 'Close' }));
    save();
    await notice();
    expect(replaced(fetchMock, SITE)).toEqual([OPENED, THEIRS, OPENED]);
  });

  it('loads the site again when a click that saves at once is refused', async () => {
    const pages = [loadFixture('site-page-1.json'), loadFixture('site-page-2-private.json')];
    const fetchMock = serve({
      [SITE]: store(siteWith([])),
      '/api/site_pages': () => listResponse(pages, 2),
    });
    render(<SitesPage param="1" rest={['1']} />);
    const add = (): Promise<HTMLElement> => screen.findByRole('button', { name: 'Add to navigation' });
    fireEvent.click(await add());
    expect(await screen.findByText(/This was changed after you opened it. Nothing was saved./)).toBeInTheDocument();

    fireEvent.click(await add());
    await waitFor(() => {
      expect(replaced(fetchMock, SITE)).toEqual([OPENED, THEIRS]);
    });
  });
});
