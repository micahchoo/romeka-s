/**
 * The Items browse query: the URL codec and the API query it sends.
 */
import { describe, expect, it } from 'vitest';
import { brandId } from '../src/api/parse';
import { matchingQuery } from '../src/api/bulk';
import {
  browseQuery,
  fieldPlaceHref,
  everyMatchQuery,
  formatBrowse,
  itemsHref,
  linksPlaceHref,
  NO_FILTERS,
  parseBrowse,
  tickedListQuery,
  withFilters,
  withoutFilter,
} from '../src/pages/items/browse';
import type { ItemBrowse } from '../src/pages/items/browse';

const parse = (query: string): ItemBrowse => parseBrowse(new URLSearchParams(query), 'table');

const PLAIN: ItemBrowse = { filters: NO_FILTERS, sort: 'newest', view: 'table', page: 1, list: null };

describe('items browse URL', () => {
  const FULL =
    'q=harbour+map&class=13&set=4&template=2&owner=3&visibility=private&site=7&media=image&sort=title&view=grid&page=3&list=Letters';
  const DASHBOARD = 'set=none&template=none&changed=2026-10-20T08%3A30%3A00Z';

  it.each([
    ['a full query', FULL, {}],
    ['any site', 'site=any', {}],
    ['no site', 'site=none', {}],
    ['any media', 'media=any', {}],
    ['no media', 'media=none', {}],
    ['other media', 'media=other', {}],
    ['a link to a record', 'links=42', {}],
    ['a link through one field', 'links=42&via=2', { links: { target: 42, via: 2 } }],
    ['links beside other filters', 'q=map&set=4&links=42&via=2&visibility=private', {}],
    ['an empty field', 'field=7%3Aempty', { field: { property: 7, presence: 'empty' } }],
    ['a filled field', 'field=7%3Afilled', { field: { property: 7, presence: 'filled' } }],
    ['a field beside other filters', 'q=map&links=42&via=2&template=2&field=7%3Aempty', {}],
    ['no set, no item type and changed by others', DASHBOARD, { itemSetId: 'none', templateId: 'none', changedSince: '2026-10-20T08:30:00Z' }],
  ])('%s reads back to the same URL', (name, query, filters) => {
    expect(formatBrowse(parse(query)).toString(), name).toBe(query);
    expect(parse(query).filters, name).toMatchObject(filters);
  });

  it.each([
    ['unknown and malformed values', 'class=abc&set=0&template=-2&owner=1.5&visibility=hidden&site=some&media=photo&sort=random&view=list&page=0&extra=1', PLAIN],
    ['a blank search', 'q=%20%20', PLAIN],
    ['a sort with no term name', 'sort=dcterms:', PLAIN],
    ['a sort with a space', 'sort=no term', PLAIN],
    ['a sort with two colons', 'sort=a:b:c', PLAIN],
    ['a link field without a record', 'via=2', PLAIN],
    ['a malformed link record', 'links=0&via=2', PLAIN],
    ['a malformed link field', 'links=42&via=x', { ...PLAIN, filters: { ...NO_FILTERS, links: { target: 42, via: null } } }],
    ['a field with no test', 'field=7', PLAIN],
    ['an unknown field test', 'field=7:blank', PLAIN],
    ['a field that is not a number', 'field=x:empty', PLAIN],
    ['field zero', 'field=0:filled', PLAIN],
    ['no field', 'field=:empty', PLAIN],
    ['an exact test without its text part', 'field=7:is', PLAIN],
    ['an empty exact text', 'field=7:is:', PLAIN],
    ['a blank exact text', 'field=7:is:%20', PLAIN],
    ['a changed time that is not a time', 'changed=last-week', PLAIN],
  ])('drops %s', (name, query, expected) => {
    expect(parse(query), name).toEqual(expected);
  });

  it('the plain list has an empty query', () => {
    expect(formatBrowse(PLAIN).toString()).toBe('');
    expect(parse('')).toEqual(PLAIN);
  });

  it('takes the remembered view only when the URL names none', () => {
    expect(parseBrowse(new URLSearchParams(''), 'grid').view).toBe('grid');
    expect(parseBrowse(new URLSearchParams('view=table'), 'grid').view).toBe('table');
  });
});

describe('items browse filters', () => {
  it('a filter change goes back to page 1', () => {
    const onPage3 = parse('page=3');
    expect(withFilters(onPage3, { visibility: 'private' }).page).toBe(1);
    expect(withoutFilter(parse('class=13&page=2'), 'classId')).toEqual(PLAIN);
  });
});

describe('browseQuery', () => {
  it.each([
    ['the plain list asks for a page at the installation page size, 25 unless stored, newest first', '', 'whole', { page: 1, perPage: 25, sortBy: 'id', sortOrder: 'desc' }],
    [
      'every filter becomes its server parameter',
      'q=map&class=13&set=4&template=2&owner=3&visibility=public&site=7&media=image&sort=modified&page=2',
      'whole',
      {
        page: 2,
        perPage: 25,
        sortBy: 'modified',
        sortOrder: 'desc',
        search: 'map',
        resourceClassId: brandId<'ClassId'>(13),
        itemSetId: brandId<'ItemSetId'>(4),
        resourceTemplateId: brandId<'TemplateId'>(2),
        ownerId: brandId<'UserId'>(3),
        isPublic: 1,
        siteId: brandId<'SiteId'>(7),
        hasMediaKind: ['local-image', 'iiif-image'],
      },
    ],
    ['private, no site and no media are the zero flags', 'visibility=private&site=none&media=none', 'part', { isPublic: 0, inSites: 0, hasMedia: 0 }],
    ['any site and any media are the one flags', 'site=any&media=any', 'part', { inSites: 1, hasMedia: 1 }],
    ['oldest sorts by id, rising', 'sort=oldest', 'part', { sortBy: 'id', sortOrder: 'asc' }],
    ['title sorts by title, rising', 'sort=title', 'part', { sortBy: 'title', sortOrder: 'asc' }],
  ])('%s', (name, query, match, expected) => {
    const sent = browseQuery(parse(query));
    if (match === 'whole') {
      expect(sent, name).toEqual(expected);
    } else {
      expect(sent, name).toMatchObject(expected);
    }
  });

  it('a field sort names the term in the URL and sends it as the sort, first to last', () => {
    const state = parse('set=4&sort=dcterms:identifier');
    expect(state.sort).toBe('dcterms:identifier');
    expect(formatBrowse(state).toString()).toBe('set=4&sort=dcterms%3Aidentifier');
    expect(browseQuery(state)).toMatchObject({ sortBy: 'dcterms:identifier', sortOrder: 'asc' });
    expect(everyMatchQuery(state)).toMatchObject({ sortBy: 'dcterms:identifier', sortOrder: 'asc' });
    expect(parse('sort=local:लेखक').sort).toBe('local:लेखक');
  });
});

describe('the download queries', () => {
  it('every match is the page query without its window', () => {
    const state = parse('q=map&set=4&links=42&via=2&media=none&sort=modified&page=3');
    const { page, perPage, ...filters } = browseQuery(state);
    expect([page, perPage]).toEqual([3, 25]);
    expect(everyMatchQuery(state)).toEqual(filters);
  });

  it('the ticked items keep the order and drop the filters', () => {
    const ticked = [brandId<'ItemId'>(12), brandId<'ItemId'>(9)];
    expect(tickedListQuery(parse('q=map&set=4&sort=title'), ticked)).toEqual({
      sortBy: 'title',
      sortOrder: 'asc',
      id: '12,9',
    });
  });
});

describe('the links filter', () => {
  it('a row of Linked from opens the address the URL reads back', () => {
    const href = linksPlaceHref(brandId<'ItemId'>(42), brandId<'PropertyId'>(2));
    expect(href).toBe('#/items?links=42&via=2');
    expect(parse(href.slice('#/items?'.length)).filters.links).toEqual({ target: 42, via: 2 });
  });

  it('a bulk change over every match selects through the same search', () => {
    expect(matchingQuery(browseQuery(parse('set=4&links=42&via=2&page=3')))).toEqual({
      item_set_id: 4,
      'property[0][type]': 'res',
      'property[0][text]': '42',
      'property[0][property]': '2',
    });
  });

  it('is sent as the res property search, and removing it leaves the plain list', () => {
    expect(browseQuery(parse('links=42&via=2'))).toMatchObject({
      'property[0][type]': 'res',
      'property[0][text]': '42',
      'property[0][property]': '2',
    });
    // `buildPropertyQuery` skips a row without a `property` key, so "any field" sends it empty.
    expect(browseQuery(parse('links=42'))).toMatchObject({ 'property[0][property]': '' });
    expect(withoutFilter(parse('links=42&via=2'), 'links')).toEqual(PLAIN);
  });
});

describe('the field filter', () => {
  it('is sent as the nex or ex property search, and removing it leaves the plain list', () => {
    expect(browseQuery(parse('field=7:empty'))).toMatchObject({
      'property[1][property]': '7',
      'property[1][type]': 'nex',
    });
    expect(browseQuery(parse('field=7:filled'))).toMatchObject({
      'property[1][property]': '7',
      'property[1][type]': 'ex',
    });
    expect(withoutFilter(parse('field=7:empty&page=2'), 'field')).toEqual(PLAIN);
  });

  it('keeps its own property row beside the links filter, so both narrow the list', () => {
    expect(matchingQuery(browseQuery(parse('links=42&field=7:empty')))).toEqual({
      'property[0][property]': '',
      'property[0][type]': 'res',
      'property[0][text]': '42',
      'property[1][property]': '7',
      'property[1][type]': 'nex',
    });
  });

  it('names one exact text, colons and all, and reads back to the same URL', () => {
    expect(parse('field=7:is:Bidar').filters.field).toEqual({ property: 7, presence: 'is', text: 'Bidar' });
    expect(parse('field=7:is:Time: 10:30').filters.field).toEqual({
      property: 7,
      presence: 'is',
      text: 'Time: 10:30',
    });
    const query = 'q=map&field=7%3Ais%3AOld+City';
    expect(formatBrowse(parse(query)).toString()).toBe(query);
  });

  it('sends an exact text as the eq property search', () => {
    expect(browseQuery(parse('field=7:is:Bidar'))).toMatchObject({
      'property[1][property]': '7',
      'property[1][type]': 'eq',
      'property[1][text]': 'Bidar',
    });
  });

  it('a field value opens the Items list that holds that exact text', () => {
    const href = itemsHref({ field: { property: brandId<'PropertyId'>(7), presence: 'is', text: 'Old City' } });
    expect(href).toBe('#/items?field=7%3Ais%3AOld+City');
    expect(parse(href.slice('#/items?'.length)).filters.field).toEqual({
      property: 7,
      presence: 'is',
      text: 'Old City',
    });
  });

  it("an item type's missing count opens the address the URL reads back", () => {
    const href = fieldPlaceHref(brandId<'TemplateId'>(2), brandId<'PropertyId'>(7));
    expect(href).toBe('#/items?template=2&field=7%3Aempty');
    expect(parse(href.slice('#/items?'.length)).filters).toMatchObject({
      templateId: 2,
      field: { property: 7, presence: 'empty' },
    });
  });
});

describe('the dashboard filters', () => {
  const query = 'set=none&template=none&changed=2026-10-20T08%3A30%3A00Z';

  it('each is sent as its server parameter', () => {
    expect(everyMatchQuery(parse(query))).toEqual({
      sortBy: 'id',
      sortOrder: 'desc',
      romekaNoItemSet: 1,
      romekaNoResourceTemplate: 1,
      romekaChangedByOthersSince: '2026-10-20T08:30:00Z',
    });
  });

  it('a dashboard line opens the address the URL reads back', () => {
    const href = itemsHref({ itemSetId: 'none' });
    expect(href).toBe('#/items?set=none');
    expect(parse(href.slice('#/items?'.length)).filters.itemSetId).toBe('none');
  });
});
