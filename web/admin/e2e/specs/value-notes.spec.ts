/**
 * The item form keeps the notes of a value (`@annotation`), which it does not show. A saved form
 * with a new title and a new order of creators leaves each note on its own value; a creator that
 * was removed and typed again is a new value and has none.
 */
import { expect, expectClean, test } from '../fixtures';
import { isArray, numberField, record } from '../harness/json';

const value = (text: string, note?: string) => ({
  type: 'literal',
  property_id: 'auto',
  '@value': text,
  ...(note === undefined
    ? {}
    : { '@annotation': { 'dcterms:source': [{ type: 'literal', property_id: 'auto', '@value': note }] } }),
});

/** The text of each value and of its note. */
const texts = (values: unknown): readonly unknown[] =>
  (isArray(values) ? values : []).map((entry) => {
    const one = record(entry, 'value');
    const notes = one['@annotation'] === undefined ? null : record(one['@annotation'], 'note')['dcterms:source'];
    return [one['@value'], isArray(notes) ? record(notes[0], 'source')['@value'] : null];
  });

test('a saved item form keeps the notes of its values', async ({ page, diagnostics }) => {
  const made = await page.request.post('/api/items', {
    data: {
      'dcterms:title': [value('E2E noted letter', 'from the cover')],
      'dcterms:creator': [value('E2E Ana', 'signed'), value('E2E Ben', 'initials'), value('E2E Cy', 'a guess')],
    },
  });
  expect(made.status(), await made.text()).toBe(200);
  const id = String(numberField(record(await made.json(), 'item'), 'o:id', 'item'));

  await page.goto(`/#/items/${id}`);
  await page.getByRole('button', { name: 'Edit this item' }).click();
  await page.getByRole('textbox', { name: 'Title', exact: true }).fill('E2E noted letter, page 1');
  await page.getByRole('button', { name: 'Remove Creator value' }).first().click();
  await page.getByRole('button', { name: 'Add value to Creator' }).click();
  await page.getByRole('textbox', { name: 'Creator', exact: true }).last().fill('E2E Ana');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.locator('[role=status]')).toHaveText('Saved.');

  const saved = record(await (await page.request.get(`/api/items/${id}`)).json(), 'item');
  expect(texts(saved['dcterms:title'])).toEqual([['E2E noted letter, page 1', 'from the cover']]);
  expect(texts(saved['dcterms:creator'])).toEqual([
    ['E2E Ben', 'initials'],
    ['E2E Cy', 'a guess'],
    ['E2E Ana', null],
  ]);
  await expectClean(diagnostics, 'save an item with notes');
});
