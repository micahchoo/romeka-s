/**
 * The notes of a value (`@annotation`) through the item, item set and media forms. No form shows
 * them, so what a form sends must hold the ones it read, each with its own value.
 */
import { describe, expect, it } from 'vitest';

import { parseMedia } from '../src/api/media';
import { asRecord, brandId, parseItem, parseItemSet } from '../src/api/parse';
import type { ValueWrite } from '../src/api/types';
import { encodeItem, encodeItemSet, encodeMedia } from '../src/api/write';
import {
  patchValue,
  removeValue,
  resourceDraftFrom,
  toValueWrites,
  type ResourceDraft,
} from '../src/app/draft';
import { pickTerm, setValueType, withTemplate } from '../src/app/value-fields';
import { mediaWriteOf } from '../src/pages/items/add-media/store';
import { putBackWrite } from '../src/pages/items/history';
import { loadFixture } from './loadFixture';

const TERM = 'dcterms:subject';
const SUBJECT = brandId<'PropertyId'>(3);

const note = (text: string) => ({
  'dcterms:source': [
    { type: 'literal', property_id: 11, property_label: 'Source', is_public: true, '@value': text },
  ],
});
const noteOf = (text: string) => ({ '@annotation': note(text) });
const common = { property_id: 3, is_public: true };

const maps = { ...common, type: 'literal', '@value': 'Maps', '@language': 'en', ...noteOf('on maps') };
const plans = { ...common, type: 'literal', '@value': 'Plans', ...noteOf('on plans') };
const plain = { ...common, type: 'literal', '@value': 'Letters' };
const address = {
  ...common,
  type: 'uri',
  '@id': 'http://example.com/1',
  'o:label': 'One',
  ...noteOf('on one'),
};
const link = { ...common, type: 'resource:item', value_resource_id: 2, ...noteOf('on a link') };

/** The document of a fixture with these Subject values, as a read answers it. */
const documentOf = (fixture: unknown, values: readonly object[]): unknown => ({
  ...asRecord(fixture, []),
  [TERM]: values.map((value) => ({
    ...value,
    property_label: 'Subject',
    ...('value_resource_id' in value ? { value_resource_name: 'items' } : {}),
  })),
});
const itemOf = (...values: readonly object[]) =>
  parseItem(documentOf(loadFixture('item-1.json'), values));
const draftOf = (...values: readonly object[]) => resourceDraftFrom(itemOf(...values));

const itemBody = (draft: ResourceDraft) =>
  encodeItem(
    { ...draft, values: toValueWrites(draft.values), itemSets: [], primaryMedia: null, sites: null },
    'update',
  );
const sent = (draft: ResourceDraft): unknown => itemBody(draft)[TERM];
const keyOf = (draft: ResourceDraft, text: string): string => {
  const found = draft.values.find((value) => value.text === text);
  if (found === undefined) {
    throw new Error(`no value ${text}`);
  }
  return found.key;
};

describe('the notes of a value', () => {
  const all = [maps, address, link, plain];

  it('go back as read from an item, an item set and a media form', () => {
    expect(sent(draftOf(...all))).toEqual(all);

    const [set] = [loadFixture('item-sets-page.json')].flat();
    const setDraft = resourceDraftFrom(parseItemSet(documentOf(set, all)));
    const setWrite = { ...setDraft, values: toValueWrites(setDraft.values), isOpen: true };
    expect(encodeItemSet(setWrite, 'update')[TERM]).toEqual(all);

    const media = parseMedia(documentOf(loadFixture('media-951.json'), all));
    const mediaDraft = resourceDraftFrom(media);
    const mediaWrite = { ...mediaDraft, values: toValueWrites(mediaDraft.values), lang: null, altText: null };
    expect(encodeMedia(mediaWrite)[TERM]).toEqual(all);
    // The description saved on the add-media panel is a full write of the media too.
    expect(encodeMedia(mediaWriteOf(media, 'A map'))[TERM]).toEqual(all);
  });

  it('go with their value in a new order', () => {
    const draft = draftOf(maps, plans, plain);
    expect(sent({ ...draft, values: [...draft.values].reverse() })).toEqual([plain, plans, maps]);
  });

  it('stay when the text, type, language or visibility changes', () => {
    const draft = draftOf(maps, plans);
    const key = keyOf(draft, 'Maps');
    expect(sent(patchValue(draft, key, { text: 'Charts', lang: 'fr', isPublic: false }))).toEqual([
      { ...maps, '@value': 'Charts', '@language': 'fr', is_public: false },
      plans,
    ]);
    const typed = patchValue(setValueType(draft, key, 'uri'), key, { text: 'http://example.com/2' });
    expect(sent(typed)).toEqual([
      { ...common, type: 'uri', '@id': 'http://example.com/2', 'o:lang': 'en', ...noteOf('on maps') },
      plans,
    ]);
    const picked = pickTerm(draft, key, { kind: 'literal', value: 'Atlases', label: 'Atlases' });
    expect(sent(picked)).toEqual([{ ...maps, '@value': 'Atlases' }, plans]);
  });

  it('stay when an edit is typed back, and when the item type changes', () => {
    const draft = draftOf(maps);
    const key = keyOf(draft, 'Maps');
    const back = patchValue(patchValue(draft, key, { text: '' }), key, { text: 'Maps' });
    expect(sent(back)).toEqual([maps]);
    expect(sent(withTemplate(draft, null, []))).toEqual([maps]);
  });

  it('go when their value is removed', () => {
    const draft = draftOf(maps, plans);
    expect(sent(removeValue(draft, keyOf(draft, 'Maps')))).toEqual([plans]);
  });

  it('are left out of the body for a value read without them', () => {
    const [value] = [sent(draftOf(plain))].flat();
    expect(value).not.toHaveProperty('@annotation');
  });
});

describe('a value put back from the history', () => {
  const literal = (text: string, lang: string | null = null): ValueWrite => ({
    term: TERM,
    propertyId: SUBJECT,
    kind: 'literal',
    type: 'literal',
    text,
    lang,
    isPublic: true,
  });
  const putBack = (now: readonly object[], before: readonly ValueWrite[]): unknown =>
    encodeItem(
      putBackWrite(itemOf(...now), {
        field: 'values',
        propertyId: SUBJECT,
        term: TERM,
        label: 'Subject',
        before: before.map((write) => ({ display: '', write })),
        after: [],
      }),
      'update',
    )[TERM];

  it('leaves the notes of the values that did not change', () => {
    expect(putBack([maps, plans], [literal('Letters'), literal('Plans'), literal('Maps', 'en')])).toEqual([
      plain,
      plans,
      maps,
    ]);
  });

  it('keeps the note of the one value that was edited', () => {
    expect(putBack([maps, plans], [literal('Charts'), literal('Plans')])).toEqual([
      { ...common, type: 'literal', '@value': 'Charts', ...noteOf('on maps') },
      plans,
    ]);
  });

  it('gives no note to a value when several were edited', () => {
    expect(putBack([maps, plans], [literal('Charts'), literal('Letters')])).toEqual([
      { ...common, type: 'literal', '@value': 'Charts' },
      plain,
    ]);
  });
});
