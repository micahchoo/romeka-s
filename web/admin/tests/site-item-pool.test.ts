/**
 * The item pool codec. Upstream's Resources form edits `o:item_pool` as a query
 * string: it shows `http_build_query($site->itemPool())` and stores
 * `parse_str($formData['item_pool'])` (`SiteAdmin/IndexController::resourcesAction`).
 */
import { describe, expect, it } from 'vitest';
import { brandId } from '../src/api/parse';
import {
  itemPoolFromQuery,
  itemSetPool,
  poolKind,
  syncSwitch,
} from '../src/pages/sites/itemPool';

describe('item pool codec', () => {
  it('a_flat_pool_parses_to_strings', () => {
    expect(itemPoolFromQuery('fulltext_search=fish+soup&item_set_id=3')).toEqual({
      fulltext_search: 'fish soup',
      item_set_id: '3',
    });
  });

  it('bracket_keys_parse_to_nested_values', () => {
    const query =
      'property[0][joiner]=and&property[0][property]=1&property[0][type]=eq&property[0][text]=Map' +
      '&resource_class_id[0]=4&resource_class_id[1]=5';
    expect(itemPoolFromQuery(query)).toEqual({
      property: [{ joiner: 'and', property: '1', type: 'eq', text: 'Map' }],
      resource_class_id: ['4', '5'],
    });
  });

  it('an_empty_query_is_an_empty_pool', () => {
    expect(itemPoolFromQuery('')).toEqual([]);
  });

  it('an_empty_bracket_appends_like_parse_str', () => {
    expect(itemPoolFromQuery('item_set_id[]=1&item_set_id[]=2')).toEqual({
      item_set_id: ['1', '2'],
    });
  });

  it('non_sequential_numeric_keys_stay_an_object', () => {
    expect(itemPoolFromQuery('a[2]=x&a[0]=y')).toEqual({ a: { '2': 'x', '0': 'y' } });
  });
});

describe('the pool the Items tab writes from item sets', () => {
  it('names each set as parse_str stores item_set_id[]', () => {
    const sets = [brandId<'ItemSetId'>(2), brandId<'ItemSetId'>(7)];
    expect(itemSetPool(sets)).toEqual({ item_set_id: ['2', '7'] });
    expect(itemSetPool([])).toEqual([]);
  });

  it.each([
    ['no set: every new item joins', [], 'every', false, { disabled: true, help: 'siteItems.syncNeedsSets' }],
    ['an empty object joins every item', {}, 'every', false, { disabled: true, help: 'siteItems.syncNeedsSets' }],
    ['no pool joins every item', null, 'every', false, { disabled: true, help: 'siteItems.syncNeedsSets' }],
    ['sets alone', { item_set_id: ['2'] }, 'sets', false, { disabled: false, help: 'siteItems.syncOffSets' }],
    ['a search', { fulltext_search: 'fish' }, 'search', false, { disabled: false, help: 'siteItems.syncOffSearch' }],
    ['sets with another filter are a search', { item_set_id: ['2'], is_public: '1' }, 'search', false, { disabled: false, help: 'siteItems.syncOffSearch' }],
    ['sync on with sets', { item_set_id: ['2'] }, 'sets', true, { disabled: false, help: 'siteItems.syncSets' }],
    // A site already syncing everything can still turn it off.
    ['sync on with everything', [], 'every', true, { disabled: false, help: 'siteItems.syncEvery' }],
  ])('tells what joins on create and what the sync switch does: %s', (name, pool, kind, on, control) => {
    expect(poolKind(pool), name).toBe(kind);
    expect(syncSwitch(on, pool), name).toEqual(control);
  });
});
