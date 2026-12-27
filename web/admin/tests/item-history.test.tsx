/**
 * The item page's History: each entry says when, who and what made it, then each field before
 * and after. "Put this value back" names the entry and the field; the server puts it back.
 */
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it } from 'vitest';
import { brandId } from '../src/api/parse';
import { ItemHistory } from '../src/pages/items/history';
import { loadFixture } from './loadFixture';
import { first, installFetch, jsonResponse, requestBody, requestsFor, route } from './stub';

const ITEM = brandId<'ItemId'>(1);

const dateChange = {
  field: 'values',
  property_id: 7,
  term: 'dcterms:date',
  label: 'Date',
  before: [{ type: 'literal', property_id: 7, is_public: true, '@value': '1950', display: '1950' }],
  after: [{ type: 'literal', property_id: 7, is_public: true, '@value': 'c. 1950', display: 'c. 1950' }],
};

const entry = (id: number, changes: readonly unknown[], source: unknown = { kind: 'edit', id: null }) => ({
  id,
  created: '2026-10-22T09:30:00+00:00',
  user: { id: 1, name: 'Admin' },
  source,
  changes,
});

const renderHistory = (onSaved: () => void = () => undefined) =>
  render(
    <Suspense fallback={null}>
      <ItemHistory item={ITEM} onSaved={onSaved} />
    </Suspense>,
  );

describe('item history', () => {
  it('states when, who and what made each change, and each field before and after', async () => {
    installFetch(
      route({
        '/api/romeka/items/1/history': () =>
          jsonResponse({
            entries: [
              entry(2, [dateChange, { field: 'visibility', before: true, after: false }], { kind: 'bulk', id: 12 }),
              entry(1, [{ field: 'item_sets', before: [], after: [{ id: 4, title: 'Letters' }] }]),
            ],
          }),
      }),
    );
    renderHistory();

    expect(await screen.findByText(/· Admin · Bulk change 12$/)).toBeInTheDocument();
    expect(screen.getByText('Date: 1950 → c. 1950')).toBeInTheDocument();
    expect(screen.getByText('Visibility: Public → Private')).toBeInTheDocument();
    expect(screen.getByText('Item sets: (none) → Letters')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: 'Put this value back' })).toHaveLength(3);
  });

  it('shows an entry whose source the server does not know, with its values to put back', async () => {
    installFetch(
      route({
        '/api/romeka/items/1/history': () =>
          jsonResponse({ entries: [entry(2, [dateChange], { kind: 'other', id: null })] }),
      }),
    );
    renderHistory();

    expect(await screen.findByText(/· Admin · Other change$/)).toBeInTheDocument();
    expect(screen.getByText('Date: 1950 → c. 1950')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Put this value back' })).toBeInTheDocument();
  });

  it('states the note of a value after it, and a private part as private', async () => {
    const said = (text: string, isPublic: boolean) => ({
      type: 'literal',
      property_id: 11,
      is_public: isPublic,
      '@value': text,
      display: text,
    });
    const noted = {
      ...first(dateChange.before),
      '@annotation': { 'dcterms:source': [said('from the stamp', true), said('ask Anna', false)] },
    };
    installFetch(
      route({
        '/api/romeka/items/1/history': () =>
          jsonResponse({ entries: [entry(2, [{ ...dateChange, before: [noted], after: [] }])] }),
      }),
    );
    renderHistory();
    expect(
      await screen.findByText('Date: 1950 (note: from the stamp, ask Anna (private)) → (none)'),
    ).toBeInTheDocument();
  });

  it('asks the server to put one change back, by its entry and its field', async () => {
    let entries = [entry(2, [dateChange, { field: 'visibility', before: true, after: false }])];
    const saved: number[] = [];
    const fetchMock = installFetch(
      route({
        '/api/romeka/items/1/history/2/put-back': () => {
          entries = [entry(3, [{ ...dateChange, before: dateChange.after, after: dateChange.before }]), ...entries];
          return jsonResponse(loadFixture('item-1.json'));
        },
        '/api/romeka/items/1/history': () => jsonResponse({ entries }),
      }),
    );
    renderHistory(() => saved.push(1));

    fireEvent.click(first(await screen.findAllByRole('button', { name: 'Put this value back' })));
    expect(await screen.findByText('The value is back. The newest change at the top says so.')).toBeInTheDocument();
    expect(saved).toHaveLength(1);
    fireEvent.click(await screen.findByText('Visibility: Public → Private').then((words) => {
      const button = words.parentElement?.querySelector('button');
      return button ?? document.body;
    }));
    await waitFor(() => {
      expect(saved).toHaveLength(2);
    });
    const asked = requestsFor(fetchMock, '/api/romeka/items/1/history/2/put-back');
    expect(asked.map(requestBody)).toEqual([{ field: 'values', property_id: 7 }, { field: 'visibility' }]);
  });

  it('says so when the item already has the value, and offers no put-back for a field that had none', async () => {
    const added = { ...dateChange, before: [] };
    installFetch(
      route({
        '/api/romeka/items/1/history': () =>
          jsonResponse({ entries: [entry(2, [dateChange]), entry(1, [added])] }),
        '/api/romeka/items/1/history/2/put-back': () => jsonResponse(loadFixture('item-1.json')),
      }),
    );
    renderHistory();

    const buttons = await screen.findAllByRole('button', { name: 'Put this value back' });
    expect(buttons).toHaveLength(1);
    fireEvent.click(buttons[0] ?? document.body);
    expect(await screen.findByText('Nothing changed: the item has this value now.')).toBeInTheDocument();
  });

  it('says when nothing is recorded yet', async () => {
    installFetch(route({ '/api/romeka/items/1/history': () => jsonResponse({ entries: [] }) }));
    renderHistory();
    expect(await screen.findByText('No change to this item is recorded yet.')).toBeInTheDocument();
  });
});
