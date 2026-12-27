/**
 * An item that is saved elsewhere while its form is open: the form's save is
 * refused with what happened, keeps what was typed, opens the saved version in
 * a new tab, and saves over it when told to.
 */
import type { Page } from '@playwright/test';
import { expect, test } from '../fixtures';

const TITLE = 'dcterms:title';

const title = (text: string): Record<string, unknown> => ({
  [TITLE]: [{ type: 'literal', property_id: 1, '@value': text }],
});

const newItem = async (page: Page, text: string): Promise<number> => {
  const body: unknown = await (await page.request.post('/api/items', { data: title(text) })).json();
  if (typeof body === 'object' && body !== null && 'o:id' in body && typeof body['o:id'] === 'number') {
    return body['o:id'];
  }
  throw new Error('the create answered no id');
};

const storedTitle = async (page: Page, id: number): Promise<unknown> => {
  const body: unknown = await (await page.request.get(`/api/items/${String(id)}`)).json();
  return typeof body === 'object' && body !== null && 'o:title' in body ? body['o:title'] : null;
};

test('a save of an item that was saved elsewhere asks, and loses nothing', async ({ page, context }) => {
  const id = await newItem(page, 'Opening title');
  await page.goto(`/#/items/${String(id)}`);
  await page.getByText('Edit this item').click();
  const field = page.getByRole('textbox', { name: 'Title', exact: true });
  await expect(field).toHaveValue('Opening title');

  const theirs = await page.request.put(`/api/items/${String(id)}`, { data: title('Their title') });
  expect(theirs.status()).toBe(200);

  await field.fill('My title');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const notice = page.getByRole('alert').filter({ hasText: 'They are still in this form.' });
  await expect(notice).toContainText('You saved this in another window on');
  await expect(field).toHaveValue('My title');
  expect(await storedTitle(page, id)).toBe('Their title');
  const folder = process.env.SAVED_SINCE_SCREENSHOTS;
  if (folder !== undefined) {
    await notice.scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${folder}/saved-since.png` });
  }

  const opened = context.waitForEvent('page');
  await notice.getByRole('link', { name: 'See the saved version in a new tab' }).click();
  const other = await opened;
  await expect(other.getByRole('heading', { name: 'Their title' })).toBeVisible();
  await other.close();

  await notice.getByRole('button', { name: 'Save mine over it' }).click();
  await expect(notice).toBeHidden();
  await expect.poll(() => storedTitle(page, id)).toBe('My title');
});
