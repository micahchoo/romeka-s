/**
 * What one row of a list describes, over a list shaped like BHC006's
 * Artifacts catalogue: one row per view, 367 rows naming another view of an
 * item a row already names, Keywords that differ between the views of 43 of
 * 274 items and a year of digitization that never does. Check asks the
 * question with that count; the folder's Lists section in Advanced holds the
 * same answer as a setting, and a column's place edited in either zoom of
 * the folder's node shows in the other. Each answer is read back from the
 * plan the screen saves.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { asRecord } from '../src/api/parse';
import type { Grain } from '../src/api/import-sections';
import { ImportPage } from '../src/pages/import/page';
import { fact, findFact } from './fact-rows';
import { SETTLED_MS, shortWaits } from './import-short-waits';
import { scenario } from './import-simple-scenarios';
import type { Scenario } from './import-simple-scenarios';
import { simpleServer } from './import-simple-server';
import { installFetch } from './stub';

shortWaits();

const AF = 'BHC006_GMT_AF.xlsx';
const COLUMNS = ['File', 'Keywords', 'Year Of Digitization'];

const GRAIN: Grain = {
  groupsWithManyRows: 274,
  rowsNamingOtherFilesOfAGroup: 367,
  columns: [
    { index: 0, header: 'File', varies: { groups: 274, disjoint: 274, of: 274 } },
    { index: 1, header: 'Keywords', varies: { groups: 43, disjoint: 0, of: 274 } },
    { index: 2, header: 'Year Of Digitization', varies: { groups: 0, disjoint: 0, of: 274 } },
  ],
};

const DUPLICATES = { kind: 'duplicate-row', slot: null, count: 367, detail: 'BHC006_GMT_AF_010b.jpg' };

const bhc006: Scenario = {
  ...scenario('bhc', 9),
  lists: [{ file: AF, rows: 690, paired: 680, normalized: 680, columns: COLUMNS, grain: GRAIN }],
  flags: [DUPLICATES],
};

const ref = (index: number) => ({ index, header: COLUMNS[index] ?? '' });
const fromColumn = (index: number) => ({ from: 'column', sheet: 'folder-list-1', column: ref(index) });

/** The list in use as one item a row, Keywords in Subject and the year in Date: the plan before the question. */
const ONE_ITEM_A_ROW: Record<string, unknown> = {
  sheets: [
    {
      id: 'folder-list-1',
      source: 's1',
      file: AF,
      hash: null,
      read: { encoding: 'auto', delimiter: 'auto', quote: '"', headerLine: 1, trim: true },
      rowKind: 'item',
      join: { on: 'fileName', column: ref(0), normalize: { caseFold: false, leadingZeros: false, separators: false } },
      itemKey: null,
      columns: COLUMNS.map((_, index) => ({ column: ref(index), options: { split: ',', type: 'literal', lang: null, private: false } })),
    },
  ],
  slots: {
    item: {
      'dcterms:subject': { sources: [fromColumn(1)], combine: 'all' },
      'dcterms:date': { sources: [fromColumn(2)], combine: 'first' },
    },
    media: {},
    itemSet: {},
  },
};

const last = (saved: readonly Record<string, unknown>[]): Record<string, unknown> => saved[saved.length - 1] ?? {};
const sheet = (plan: Record<string, unknown>): Record<string, unknown> => asRecord(Array.isArray(plan['sheets']) ? plan['sheets'][0] : null, []);
const rules = (plan: Record<string, unknown>, kind: 'item' | 'media'): Record<string, unknown> => asRecord(asRecord(plan['slots'], [])[kind], []);
const sourcesOf = (plan: Record<string, unknown>, kind: 'item' | 'media', slot: string): unknown => {
  const rule = rules(plan, kind)[slot];
  return rule === undefined ? undefined : asRecord(rule, [])['sources'];
};

/** Simple's "Where each column goes" is on the folder's Structure node; Advanced's list settings are in its Lists section. */
const open = (screenName: string, plan: Record<string, unknown>): ReturnType<typeof simpleServer> => {
  const server = simpleServer(bhc006, plan);
  installFetch(server.handler);
  const [mode, name] = screenName.split('/');
  render(<ImportPage param="1" rest={['1', mode ?? 'simple', name ?? 'structure']} />);
  if (mode === 'simple' && name === 'structure') {
    void screen.findByRole('button', { name: 'Where each column goes' }, { timeout: 5000 }).then((button) => {
      fireEvent.click(button);
    });
  }
  return server;
};

const block = async (): Promise<HTMLElement> => screen.findByRole('region', { name: AF }, { timeout: 5000 });
const levelGroup = (element: HTMLElement, column: string): HTMLElement => within(element).getByRole('group', { name: `Where the values of ${column} go` });

afterEach(() => {
  window.location.hash = '';
});

/**
 * Answers "one file" in the folder's Lists section and returns the plan it saved. The question with
 * its count and suggestion is Check's "Two rows for one item" (below) and Structure's "Each row describes".
 */
const answeredOneFile = async (): Promise<Record<string, unknown>> => {
  const server = open('advanced/lists', ONE_ITEM_A_ROW);
  const af = await block();
  const kind = await within(af).findByRole('combobox', { name: 'Each row describes' }, { timeout: 5000 });
  expect(kind).toHaveValue('item');
  fireEvent.change(kind, { target: { value: 'media' } });
  await waitFor(() => {
    expect(sheet(last(server.saved))['rowKind']).toBe('media');
  }, { timeout: 3000 });
  expect(kind).toHaveValue('media');
  const plan = last(server.saved);
  cleanup();
  return plan;
};

describe('each row describes one file, on the folder’s node', () => {
  it('saves media rows that join by file name', async () => {
    const plan = await answeredOneFile();
    expect(asRecord(sheet(plan)['join'], [])['on']).toBe('fileName');
  }, 20_000);

  it('keeps Keywords, which vary in 43 of 274 items, and the year on the item, and still shows the count', async () => {
    const plan = await answeredOneFile();
    expect(sourcesOf(plan, 'item', 'dcterms:subject')).toEqual([fromColumn(1)]);
    expect(sourcesOf(plan, 'media', 'dcterms:subject')).toBeUndefined();
    expect(sourcesOf(plan, 'item', 'dcterms:date')).toEqual([fromColumn(2)]);
    open('simple/structure', plan);
    const af = await block();
    const keywords = await waitFor(() => levelGroup(af, 'Keywords'), { timeout: 3000 });
    expect(within(keywords).getByRole('button', { name: 'Item suggested' })).toHaveAttribute('aria-pressed', 'true');
    expect(within(keywords).getByRole('button', { name: 'Each file' })).toHaveAttribute('aria-pressed', 'false');
    expect(keywords.closest('tr')).toHaveTextContent('differs in 43/274');
    const year = levelGroup(af, 'Year Of Digitization');
    expect(within(year).getByRole('button', { name: 'Item suggested' })).toHaveAttribute('aria-pressed', 'true');
    expect(year.closest('tr')).toHaveTextContent('differs in 0/274');
  }, 20_000);

  it('moves Keywords to each file when the person says so', async () => {
    const plan = await answeredOneFile();
    const server = open('simple/structure', plan);
    const keywords = await waitFor(async () => levelGroup(await block(), 'Keywords'), { timeout: 5000 });
    fireEvent.click(within(keywords).getByRole('button', { name: 'Each file' }));
    await waitFor(() => {
      expect(sourcesOf(last(server.saved), 'media', 'dcterms:subject')).toEqual([fromColumn(1)]);
    }, { timeout: 3000 });
    expect(sourcesOf(last(server.saved), 'item', 'dcterms:subject')).toBeUndefined();
  }, 20_000);
});

describe('the same plan in Advanced', () => {
  it('shows media rows and each column’s place, and its edit shows in Simple', async () => {
    const plan = await answeredOneFile();
    const advanced = open('advanced/lists', plan);
    const af = await block();
    expect(await within(af).findByRole('combobox', { name: 'Each row describes' }, { timeout: 5000 })).toHaveValue('media');
    const keywords = await within(af).findByRole('combobox', { name: 'Where the values of Keywords go' }, { timeout: 5000 });
    expect(keywords).toHaveValue('item');
    expect(keywords.closest('td')).toHaveTextContent('Varies in 43 of 274 items.');
    const year = within(af).getByRole('combobox', { name: 'Where the values of Year Of Digitization go' });
    expect(year).toHaveValue('item');
    fireEvent.change(year, { target: { value: 'file' } });
    await waitFor(() => {
      expect(sourcesOf(last(advanced.saved), 'media', 'dcterms:date')).toEqual([fromColumn(2)]);
    }, { timeout: 3000 });
    const edited = last(advanced.saved);
    cleanup();

    open('simple/structure', edited);
    const yearInSimple = await waitFor(async () => levelGroup(await block(), 'Year Of Digitization'), { timeout: 5000 });
    expect(within(yearInSimple).getByRole('button', { name: 'Each file' })).toHaveAttribute('aria-pressed', 'true');
  }, 30_000);
});

describe('Check: two rows for one item', () => {
  it('offers first, and suggests, that each row describes one file, and that answer saves media rows', async () => {
    const server = open('simple/check', ONE_ITEM_A_ROW);
    const questions = await screen.findByRole('listbox', { name: 'Questions' }, { timeout: 5000 });
    fireEvent.click(within(questions).getByRole('option', { name: 'Two rows for one item' }));
    const card = await screen.findByRole('region', { name: /Two rows for one item/ });
    const options = within(within(card).getByRole('group', { name: /^Answer for all/ })).getAllByRole('button');
    expect(options.map((option) => option.textContent)).toEqual(['Each row describes one file✓ suggested', 'Keep as they are', 'Leave out']);
    expect(options[0]).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(within(card).getByRole('button', { name: 'Use the suggested answer' }));
    await waitFor(() => {
      expect(sheet(last(server.saved))['rowKind']).toBe('media');
    }, { timeout: 3000 });
    expect(sourcesOf(last(server.saved), 'item', 'dcterms:subject')).toEqual([fromColumn(1)]);
  }, 20_000);
});

describe('Add: questions nobody answered in Check', () => {
  /** BHC006 with items of three views and no title: both suggestions edit the plan. */
  const untitled: Scenario = {
    ...bhc006,
    groups: [{ files: '3', folder: 'Artifacts', media: 'image', row: true, count: 274, from: 0 }],
    flags: [DUPLICATES],
    untitled: 274,
  };
  const openAdd = (plan: Record<string, unknown>): ReturnType<typeof simpleServer> => {
    const server = simpleServer(untitled, plan);
    installFetch(server.handler);
    render(<ImportPage param="1" rest={['1', 'simple', 'add']} />);
    return server;
  };
  const titleOf = (plan: Record<string, unknown>): unknown => sourcesOf(plan, 'item', 'dcterms:title');

  it('writes each row as one file and the item code as the title, and says both with a way back to Check', async () => {
    const server = openAdd(ONE_ITEM_A_ROW);
    const rows = await findFact('Rows describe files');
    expect(rows).toHaveTextContent(AF);
    expect(within(rows).getByRole('link', { name: 'Change it' })).toHaveAttribute('href', '#/import/1/simple/check');
    const title = fact('Titles');
    expect(title).toHaveTextContent('From the item code');
    expect(within(title).getByRole('link', { name: 'Change it' })).toHaveAttribute('href', '#/import/1/simple/check');
    await waitFor(() => {
      expect(sheet(last(server.saved))['rowKind']).toBe('media');
    }, { timeout: 3000 });
    const plan = last(server.saved);
    expect(asRecord(sheet(plan)['join'], [])['on']).toBe('fileName');
    expect(titleOf(plan)).toEqual([{ from: 'group', name: 'identifier' }]);
    expect(asRecord(plan['simple'], [])['answered']).toEqual(['untitled', 'duplicate-row']);
    const saves = server.saved.length;
    await new Promise((resolve) => setTimeout(resolve, SETTLED_MS));
    expect(server.saved).toHaveLength(saves);
  }, 20_000);

  it('keeps one item a row for a person who answered "leave them out" on two rows for one item', async () => {
    const server = openAdd({ ...ONE_ITEM_A_ROW, flags: { 'duplicate-row': 'leave' }, simple: { answered: ['duplicate-row'] } });
    await waitFor(() => {
      expect(titleOf(last(server.saved))).toEqual([{ from: 'group', name: 'identifier' }]);
    }, { timeout: 5000 });
    expect(server.saved.map((plan) => sheet(plan)['rowKind'])).not.toContain('media');
    expect(screen.queryByText('Rows describe files')).toBeNull();
  }, 20_000);
});
