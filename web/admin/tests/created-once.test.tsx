/**
 * A create that is sent again after its answer was lost. The form keeps one key
 * for its record, and newer text goes into the record that is there.
 */
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { CreatedOnce } from '../src/api/created-once';
import { ApiError } from '../src/api/client';
import { isRecord } from '../src/api/parse';
import { ItemsPage } from '../src/pages/items/page';
import { classRoutes } from './class-routes';
import { loadFixture } from './loadFixture';
import { first, installFetch, jsonResponse, listResponse, requestBody, requestsFor } from './stub';

const failed = (status: number, body: unknown = {}): ApiError => new ApiError(status, null, 'no', null, body);

/** The key of each send of one save after another, each ending with `error`. */
const keysOf = async (creates: CreatedOnce<'ItemId'>, errors: readonly Error[]): Promise<string[]> => {
  const keys: string[] = [];
  for (const error of errors) {
    await expect(
      creates.save({
        create: (key) => {
          keys.push(key);
          return Promise.reject(error);
        },
        update: () => Promise.reject(new Error('no update')),
      }),
    ).rejects.toBe(error);
  }
  return keys;
};

describe('the key of a create', () => {
  it('stays the same until the record it made is deleted', async () => {
    const [lost, refused, gone, after] = await keysOf(new CreatedOnce(), [
      new TypeError('network'),
      failed(422),
      failed(404),
      failed(500),
    ]);
    expect(lost).toMatch(/^[0-9a-f]{32}$/);
    expect(refused).toBe(lost);
    expect(gone).toBe(lost);
    expect(after).not.toBe(lost);
  });

  it('is another one in another form', async () => {
    const lost = [new TypeError('network')];
    expect(await keysOf(new CreatedOnce(), lost)).not.toEqual(await keysOf(new CreatedOnce(), lost));
  });
});

describe('the add form of an item', () => {
  afterEach(() => {
    window.location.hash = '';
  });

  it('saves newer text into the item that the lost answer made', async () => {
    const item = loadFixture('item-1.json');
    const stored = isRecord(item) ? { ...item, 'o:site': [{ '@id': 'x', 'o:id': 5 }] } : {};
    let sends = 0;
    const lists: Readonly<Record<string, () => Response>> = {
      '/api/users': () => listResponse(loadFixture('users-page.json'), 2),
      ...classRoutes,
      '/api/resource_templates': () => jsonResponse(loadFixture('resource-templates-page.json')),
      '/api/properties': () => jsonResponse(loadFixture('properties-page.json')),
      '/api/item_sets': () => jsonResponse(loadFixture('item-sets-page.json')),
      '/api/data_types': () => jsonResponse(loadFixture('data-types-page.json')),
      '/api/sites': () => jsonResponse(loadFixture('sites-page.json')),
      '/api/items/1': () => jsonResponse(stored),
    };
    const fetchMock = installFetch((url, init) => {
      if (url.pathname === '/api/items' && init?.method === 'POST') {
        sends += 1;
        if (sends === 1) {
          throw new TypeError('Failed to fetch');
        }
        const errors = { error: 'Saved already.', 'o:id': 1, romeka_revision: '0@2024-01-02T10:00:00' };
        return jsonResponse({ errors }, { status: 409 });
      }
      return (lists[url.pathname] ?? (() => jsonResponse({ errors: { error: 'unexpected' } }, { status: 404 })))();
    });
    render(<ItemsPage param="new" />);
    const title = await screen.findByLabelText('Title');
    const add = screen.getByRole('button', { name: 'Add item' });
    fireEvent.change(title, { target: { value: 'Draft' } });
    fireEvent.click(add);
    await waitFor(() => {
      expect(sends).toBe(1);
      expect(add).toBeEnabled();
    });
    fireEvent.change(title, { target: { value: 'Final' } });
    fireEvent.click(add);

    await waitFor(() => {
      expect(window.location.hash).toBe('#/items/1');
    });
    const keys = requestsFor(fetchMock, '/api/items')
      .filter((request) => request.init?.method === 'POST')
      .map((request) => new Headers(request.init?.headers).get('Idempotency-Key'));
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    const put = requestBody(
      first(requestsFor(fetchMock, '/api/items/1').filter((request) => request.init?.method === 'PUT')),
    );
    expect(put['romeka_replaces']).toBe('0@2024-01-02T10:00:00');
    expect(put['dcterms:title']).toMatchObject([{ '@value': 'Final' }]);
    // The site that the item joined by itself stays.
    expect(put['o:site']).toEqual([{ 'o:id': 5 }]);
  });
});
