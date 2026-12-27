/**
 * A part of a page that does not arrive, with unsaved work on the page: every script asked for
 * after the page has opened fails, as on a lost connection. The page and the work stay.
 */
import type { Page } from '@playwright/test';
import { expect, test } from '../fixtures';
import { isArray, numberField, record } from '../harness/json';
import { SITE_TITLE } from '../harness/seed';

const SCRIPTS = '**/assets/*.js';

const FAILED = 'This part did not load.';

/** `Try again` asks for the file again, which fails, and then again once the scripts are back. */
const askAgainTwice = async (page: Page): Promise<void> => {
  const failed = page.getByRole('alert').filter({ hasText: FAILED });
  await expect(failed.first()).toBeVisible();
  const asked = page.waitForEvent('requestfailed', (request) => request.resourceType() === 'script');
  await failed.first().getByRole('button', { name: 'Try again' }).click();
  await asked;
  await expect(failed.first()).toBeVisible();
  await page.unroute(SCRIPTS);
  await failed.first().getByRole('button', { name: 'Try again' }).click();
  await expect(failed).toHaveCount(0);
};

test('the page editor keeps the draft when the form of a block does not load', async ({ page }) => {
  await page.goto('/#/sites');
  await page.getByRole('link', { name: SITE_TITLE }).click();
  await page.getByRole('link', { name: 'Welcome' }).click();
  const title = page.getByRole('textbox', { name: 'Title', exact: true });
  const stored = await title.inputValue();
  await title.fill('Typed, not saved');
  await expect(page.locator('.canvas-card').first()).toBeVisible();

  await page.route(SCRIPTS, (route) => route.abort());
  await page.locator('.canvas-card').first().click();
  await expect(page.getByRole('alert').filter({ hasText: FAILED }).first()).toBeVisible();
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await save.click();
  await expect(page.getByText('Saved.')).toBeVisible();
  await askAgainTwice(page);

  await expect(page.locator('.block-inspector .block-form').first()).toBeVisible();
  await page.getByRole('button', { name: 'Page', exact: true }).click();
  await expect(title).toHaveValue('Typed, not saved');
  await title.fill(stored);
  await save.click();
  await expect(page.getByText('Saved.')).toBeVisible();
});

test('the item form keeps its values when the picker of a term list does not load', async ({
  page,
}) => {
  const api = page.request;
  const post = async (path: string, data: unknown): Promise<number> => {
    const answer = await api.post(path, { data });
    expect(answer.status(), await answer.text()).toBe(200);
    return numberField(record(await answer.json(), path), 'o:id', path);
  };
  const property = async (term: string): Promise<number> => {
    const found: unknown = await (await api.get(`/api/properties?term=${term}`)).json();
    return numberField(record(isArray(found) ? found[0] : null, term), 'o:id', term);
  };
  const list = await post('/api/custom_vocabs', { 'o:label': 'E2E moods', 'o:terms': ['Calm'] });
  await post('/api/resource_templates', {
    'o:label': 'E2E mood type',
    'o:resource_template_property': [
      { 'o:property': { 'o:id': await property('dcterms:title') } },
      {
        'o:property': { 'o:id': await property('dcterms:type') },
        'o:data_type': [`customvocab:${String(list)}`],
      },
    ],
  });
  await page.goto('/#/items/new');
  const title = page.getByRole('textbox', { name: /^Title/ }).first();
  await title.fill('Typed, not saved');

  await page.route(SCRIPTS, (route) => route.abort());
  await page.getByLabel('Item type', { exact: true }).selectOption({ label: 'E2E mood type' });
  await askAgainTwice(page);

  await expect(page.getByRole('combobox', { name: /E2E moods/ })).toBeVisible();
  await expect(title).toHaveValue('Typed, not saved');
  await page.getByRole('button', { name: 'Add item' }).click();
  await expect(page.getByRole('heading', { name: 'Typed, not saved' })).toBeVisible();
});
