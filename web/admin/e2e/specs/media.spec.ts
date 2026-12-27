/**
 * The media pages render the stored files. `romeka import media` writes the
 * original plus the three thumbnails, so the browse cell shows the square
 * derivative and the show page the large one beside the original in the
 * derivative list. These specs prove each URL resolves on this run's origin and
 * that the browser decodes the bytes, which is the check a jsdom test cannot
 * make.
 */
import type { APIRequestContext, Locator, Page, Route } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

import { expect, expectClean, test } from '../fixtures';
import { isArray, numberField, record } from '../harness/json';
import { settled } from '../harness/preview';
import { MEDIA_FILE, SITE_SLUG } from '../harness/seed';
import { readHarness, REPO_ROOT } from '../harness/state';

/** The seeded PNG is 8 by 8. The square thumbnail is cropped and scaled to 200. */
const ORIGINAL_WIDTH = 8;
const SQUARE_WIDTH = 200;

const srcOf = async (locator: Locator, what: string): Promise<string> => {
  const src = await locator.getAttribute('src');
  if (src === null) {
    throw new Error(what);
  }
  return src;
};

/** The decoded size the browser reports, and whether it finished loading. */
const decodedOf = async (
  locator: Locator,
): Promise<{ readonly complete: boolean; readonly width: number }> =>
  locator.evaluate((image: HTMLImageElement) => ({
    complete: image.complete,
    width: image.naturalWidth,
  }));

test('the media list renders the square thumbnail, which resolves and decodes', async ({
  page,
  diagnostics,
}) => {
  await page.goto('/#/media');
  const preview = page.locator('table img.media-image').first();
  await expect(preview).toBeVisible();

  // The importer generated the derivatives, so the cell shows the square one
  // under this run's origin rather than the original file.
  const src = await srcOf(preview, 'the media list preview has no src');
  expect(src.startsWith(`${readHarness().baseUrl}/files/square/`)).toBe(true);

  const response = await page.request.get(src);
  expect(response.status()).toBe(200);
  expect(response.headers()['content-type']).toBe('image/jpeg');

  const decoded = await decodedOf(preview);
  expect(decoded.complete).toBe(true);
  expect(decoded.width).toBe(SQUARE_WIDTH);
  await expectClean(diagnostics, 'media list');
});

test('a media row opens its show page with the large thumbnail and the original', async ({
  page,
  diagnostics,
}) => {
  await page.goto('/#/media');
  await page.getByRole('link', { name: MEDIA_FILE }).click();
  await expect(page).toHaveURL(/#\/media\/\d+$/);

  // The stage's picture, which is the large derivative (see the media stage spec).
  const hero = page.locator('img.media-stage-image');
  await expect(hero).toBeVisible();
  const src = await srcOf(hero, 'the media show page has no stage src');
  expect(src.startsWith(`${readHarness().baseUrl}/files/large/`)).toBe(true);

  // The bytes are a real image, not just a 200 from a file store. The large
  // derivative is not upscaled, so it stays the size of the seeded PNG.
  const response = await page.request.get(src);
  expect(response.status()).toBe(200);
  expect(response.headers()['content-type']).toBe('image/jpeg');

  const decoded = await decodedOf(hero);
  expect(decoded.complete).toBe(true);
  expect(decoded.width).toBe(ORIGINAL_WIDTH);

  // The store kept the original beside the derivatives, and the page links to
  // it with the PNG content type.
  const original = page.locator('.derivative-list a', { hasText: 'original' });
  const originalHref = await original.getAttribute('href');
  expect(originalHref?.startsWith(`${readHarness().baseUrl}/files/original/`)).toBe(true);
  expect(originalHref?.endsWith('.png')).toBe(true);
  const originalResponse = await page.request.get(originalHref ?? '');
  expect(originalResponse.status()).toBe(200);
  expect(originalResponse.headers()['content-type']).toBe('image/png');

  await expectClean(diagnostics, 'media show');
});

/** A 0.2 s silent MP3, so the upload is a file the browser could play. */
const MP3_BASE64 =
  'SUQzBAAAAAAAIlRTU0UAAAAOAAADTGF2ZjYyLjMuMTAwAAAAAAAAAAAAAAD/4zjAAAAAAAAAAAAASW5mbwAAAA8AAAAFAAACQACAgICAgICAgICAgICAgICAgICAoKCgoKCgoKCgoKCgoKCgoKCgoKDAwMDAwMDAwMDAwMDAwMDAwMDAwODg4ODg4ODg4ODg4ODg4ODg4ODg//////////////////////////8AAAAATGF2YzYyLjExAAAAAAAAAAAAAAAAJALAAAAAAAAAAkCzYEFYAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD/4xjEAAAAA0gAAAAATEFNRTMuMTAxIChiZXRhIDMpVVVVVVVVVVVVVVVVVVVVVVVVVVVVVUxBTUUzLjEwMSAoYmV0YSAzKVX/4xjEOwAAA0gAAAAAVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVX/4xjEdgAAA0gAAAAAVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVX/4xjEsQAAA0gAAAAAVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVX/4xjExAAAA0gAAAAAVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVU=';

test('a media list row for an mp3 shows the audio placeholder and no broken image', async ({
  page,
  diagnostics,
}) => {
  const created = await page.request.post('/api/items', {
    multipart: {
      data: JSON.stringify({
        'o:is_public': true,
        'o:media': [{ 'o:ingester': 'upload', file_index: 0, 'o:is_public': true }],
      }),
      file: { name: 'tone.mp3', mimeType: 'audio/mpeg', buffer: Buffer.from(MP3_BASE64, 'base64') },
    },
  });
  expect(created.status(), await created.text()).toBe(200);
  const item = numberField(record(await created.json(), 'item'), 'o:id', 'item');
  const media = await mediaIdOf(page.request, item);

  await page.goto('/#/media');
  const row = await rowOf(page, media);
  await expect(row).toHaveCount(1);

  // The row has no image at all, and its cell names the kind and the file.
  await expect(row.locator('[data-kind="audio"]')).toBeVisible();
  await expect(row.locator('img')).toHaveCount(0);
  await expect(row).toContainText('Audio');
  await expect(row).toContainText('MP3');

  // Every image the table does show is a decoded picture.
  await expect
    .poll(
      async () =>
        page.locator('table img').evaluateAll(
          (images) =>
            images.filter(
              (image) =>
                !(image instanceof HTMLImageElement) || !image.complete || image.naturalWidth === 0,
            ).length,
        ),
      { message: 'a media list cell shows an image the browser could not decode' },
    )
    .toBe(0);

  await expectClean(diagnostics, 'media list with an mp3');
});

test('the Kind filter lists one kind and keeps the filter in the URL', async ({
  page,
  diagnostics,
}) => {
  const created = await page.request.post('/api/items', {
    multipart: {
      data: JSON.stringify({
        'o:is_public': true,
        'o:media': [{ 'o:ingester': 'upload', file_index: 0, 'o:is_public': true }],
      }),
      file: {
        name: 'filter-tone.mp3',
        mimeType: 'audio/mpeg',
        buffer: Buffer.from(MP3_BASE64, 'base64'),
      },
    },
  });
  expect(created.status(), await created.text()).toBe(200);
  const item = numberField(record(await created.json(), 'item'), 'o:id', 'item');
  const media = await mediaIdOf(page.request, item);

  await page.goto('/#/media');
  const picture = page.locator('tbody tr', { hasText: MEDIA_FILE });
  await expect(picture).toHaveCount(1);
  const audio = await rowOf(page, media);
  await expect(audio).toHaveCount(1);

  await page.getByLabel('Kind').selectOption('audio');
  await expect(audio).toHaveCount(1);
  await expect(picture).toHaveCount(0);
  await expect(page).toHaveURL(/#\/media\?kind=audio$/);

  await page.reload();
  await expect(page.getByLabel('Kind')).toHaveValue('audio');
  await expect(audio).toHaveCount(1);
  await expect(picture).toHaveCount(0);

  await expectClean(diagnostics, 'media kind filter');
});

/** A corpus file the running server turns into derivatives with ffmpeg or
 * poppler. Read from the repository so the matrix and this spec use one copy. */
const corpus = (name: string): Buffer =>
  readFileSync(join(REPO_ROOT, 'fixtures', 'media-kinds', name));

/** Upload one corpus file as the only media of a new public item, and answer
 * the item's id. */
const uploadItem = async (
  request: APIRequestContext,
  name: string,
  mediaType: string,
): Promise<number> => {
  const answer = await request.post('/api/items', {
    multipart: {
      data: JSON.stringify({
        'o:is_public': true,
        'dcterms:title': [{ type: 'literal', '@value': name }],
        'o:media': [{ 'o:ingester': 'upload', file_index: 0, 'o:is_public': true }],
      }),
      file: { name, mimeType: mediaType, buffer: corpus(name) },
    },
  });
  expect(answer.status(), await answer.text()).toBe(200);
  const created: unknown = await answer.json();
  const item = record(created, 'item');
  return numberField(item, 'o:id', 'item');
};

test('a video poster reaches the admin list and the public player', async ({
  page,
  diagnostics,
}) => {
  const item = await uploadItem(page.request, 'video.mp4', 'video/mp4');
  const media = await mediaIdOf(page.request, item);
  // The list reads its rows once, and the worker makes the picture after the upload.
  await settled(page.request, media);

  // The admin list shows the square derivative as the row's picture, not the
  // video placeholder.
  await page.goto('/#/media');
  const row = await rowOf(page, media);
  await expect(row).toHaveCount(1);
  const cell = row.locator('img.media-image');
  await expect(cell).toBeVisible();
  const src = await srcOf(cell, 'the video row has no picture');
  expect(src.startsWith(`${readHarness().baseUrl}/files/square/`)).toBe(true);
  const derivative = await page.request.get(src);
  expect(derivative.status()).toBe(200);
  expect(derivative.headers()['content-type']).toBe('image/jpeg');

  // The public item page plays the file with that still as its poster, and
  // asks for the header rather than the whole recording.
  await page.goto(`/s/${SITE_SLUG}/item/${String(item)}`);
  const video = page.locator('.media-render video').first();
  await expect(video).toBeVisible();
  const poster = await video.getAttribute('poster');
  expect(poster?.startsWith(`${readHarness().baseUrl}/files/large/`), String(poster)).toBe(true);
  expect(await video.getAttribute('preload')).toBe('metadata');
  const still = await page.request.get(poster ?? '');
  expect(still.status()).toBe(200);
  expect(still.headers()['content-type']).toBe('image/jpeg');
  await expectClean(diagnostics, 'video poster');
});

test('a ?t= link opens the player there, and a value that is not a number is ignored', async ({
  page,
  diagnostics,
}) => {
  const item = await uploadItem(page.request, 'video.mp4', 'video/mp4');
  const media = await mediaIdOf(page.request, item);

  // The fixture is half a second long; 0.2 s is a moment inside it. The loader
  // writes a media fragment on the source, so the browser seeks with no script.
  await page.goto(`/s/${SITE_SLUG}/media/${String(media)}?t=0.2`);
  const video = page.locator('.media-render video').first();
  await expect(video).toHaveAttribute('src', /#t=0\.2$/);
  await expect
    .poll(() => video.evaluate((node: HTMLVideoElement) => node.currentTime))
    .toBeGreaterThan(0.15);

  if (process.env.START_TIME_EVIDENCE === '1') {
    // The fixture burns its timecode into the frame, so the photograph shows
    // which moment the browser opened at. The plain load is the page the
    // renderer emitted before this unit, byte for byte.
    const prefix = process.env.START_TIME_EVIDENCE_PREFIX ?? 'start-time';
    const frame = async (name: string): Promise<void> => {
      await video.evaluate(async (node: HTMLVideoElement) => {
        node.playbackRate = 0.25;
        await node.play().catch(() => undefined);
      });
      await page.waitForTimeout(120);
      await video.evaluate((node: HTMLVideoElement) => {
        node.pause();
      });
      await video.screenshot({ path: join(REPO_ROOT, '.evidence', name) });
    };
    await page.setViewportSize({ width: 1280, height: 900 });
    await frame(`${prefix}-cued-1280.png`);
    await page.setViewportSize({ width: 375, height: 812 });
    await frame(`${prefix}-cued-375.png`);
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.goto(`/s/${SITE_SLUG}/media/${String(media)}`);
    await frame(`${prefix}-plain-1280.png`);
  }

  // A broken link is no start: the page plays from the beginning.
  await page.goto(`/s/${SITE_SLUG}/media/${String(media)}?t=later`);
  await expect(page.locator('.media-render video').first()).not.toHaveAttribute('src', /#t=/);
  await expectClean(diagnostics, '?t=');
});

test('a PDF first page is the media list thumbnail', async ({ page, diagnostics }) => {
  const item = await uploadItem(page.request, 'doc.pdf', 'application/pdf');
  const media = await mediaIdOf(page.request, item);
  // The list reads its rows once, and the worker makes the picture after the upload.
  await settled(page.request, media);

  await page.goto('/#/media');
  const row = await rowOf(page, media);
  await expect(row).toHaveCount(1);
  const cell = row.locator('img.media-image');
  await expect(cell).toBeVisible();
  const src = await srcOf(cell, 'the PDF row has no picture');
  expect(src.startsWith(`${readHarness().baseUrl}/files/square/`)).toBe(true);
  const pageImage = await page.request.get(src);
  expect(pageImage.status()).toBe(200);
  expect(pageImage.headers()['content-type']).toBe('image/jpeg');
  await expectClean(diagnostics, 'PDF first page');
});

/** The only file's id on the item `item`. */
const mediaIdOf = async (request: APIRequestContext, item: number): Promise<number> => {
  const answer = await request.get(`/api/items/${String(item)}`);
  expect(answer.status(), await answer.text()).toBe(200);
  const doc = record(await answer.json(), 'item');
  const media = doc['o:media'];
  if (!isArray(media) || media.length === 0) {
    throw new Error('the item has no media');
  }
  return numberField(record(media[0], 'media'), 'o:id', 'media');
};

/** A browse row picked by the show page its own upload returned, because every
 * spec shares one database and another may have left a file of the same name.
 * The list shows 25 rows at a time, so the row may need the pager: turn it until
 * the page the row is on is the one on screen. */
const rowOf = async (page: Page, media: number): Promise<Locator> => {
  const row = page
    .locator('tbody tr')
    .filter({ has: page.locator(`a[href="#/media/${String(media)}"]`) });
  const pager = page.locator('.pager');
  await expect(pager).toBeVisible();
  for (let shown = 1; ; shown += 1) {
    if ((await row.count()) === 1) {
      return row;
    }
    const next = page.getByRole('button', { name: 'Next' });
    if (await next.isDisabled()) {
      throw new Error(`no media row links to #/media/${String(media)}`);
    }
    await next.click();
    await expect(pager).toContainText(`Page ${String(shown + 1)} of`);
  }
};

/** The public card of one item, found by the page it links to, so a card another
 * spec added to the same site is not counted here. */
const itemCard = (page: Page, item: number): Locator =>
  page
    .locator('li.item')
    .filter({ has: page.locator(`a[href="/s/${SITE_SLUG}/item/${String(item)}"]`) });

/** A policy with no `unsafe-eval`: the vendored viewer must run under it. */
const PAGE_POLICY =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; connect-src 'self' blob:; font-src 'self'";

test('a PDF file page draws the browser reader and keeps the card for a phone', async ({
  page,
  diagnostics,
}) => {
  const item = await uploadItem(page.request, 'doc.pdf', 'application/pdf');
  const media = await mediaIdOf(page.request, item);
  await page.goto(`/s/${SITE_SLUG}/media/${String(media)}`);

  const reader = page.locator('.pdf-object');
  await expect(reader).toBeVisible();
  await expect(reader).toHaveAttribute('type', 'application/pdf');
  const source = await reader.getAttribute('data');
  expect(source).toMatch(/\/files\/original\/[\da-f]+\.pdf$/);
  // The harness serves the stored bytes with a generic type, where the deployed
  // origin sends the stored `o:media_type`; the object names the type it needs.
  const answer = await page.request.get(source ?? '');
  expect(answer.status()).toBe(200);

  // A phone cannot draw a scrollable inline PDF, so the card waits for the
  // rule that swaps the two; on a desktop it stays out of the way.
  await expect(page.locator('.pdf-reader-page > .pdf-card')).toBeHidden();
  await expect(page.locator('.pdf-object .pdf-card')).toHaveCount(1);
  await expectClean(diagnostics, 'PDF file page');
});

test.describe('on a phone', () => {
  // Pixel 5: a phone under 40rem, which is where the card rule starts.
  test.use({ viewport: { width: 393, height: 851 }, deviceScaleFactor: 2.75, isMobile: true, hasTouch: true });

  test('a PDF file page shows the card instead of the reader', async ({ page }) => {
    const item = await uploadItem(page.request, 'doc.pdf', 'application/pdf');
    const media = await mediaIdOf(page.request, item);
    await page.goto(`/s/${SITE_SLUG}/media/${String(media)}`);

    await expect(page.locator('.pdf-object')).toBeHidden();
    const card = page.locator('.pdf-reader-page > .pdf-card');
    await expect(card).toBeVisible();
    await expect(card).toContainText('PDF ·');
    const href = await card.getAttribute('href');
    const answer = await page.request.get(href ?? '');
    expect(answer.status()).toBe(200);
  });
});

test('a 3D file loads its viewer only when the reader asks, under the site policy', async ({
  page,
}) => {
  const item = await uploadItem(page.request, 'model.glb', 'model/gltf-binary');
  const media = await mediaIdOf(page.request, item);

  const library: string[] = [];
  page.on('request', (request) => {
    if (request.url().includes('/model-viewer-umd.min.js')) {
      library.push(request.url());
    }
  });
  // Chromium reports a blocked script or a refused eval as a console error, so
  // the policy's own report is the evidence: no violation may name the viewer.
  const reported: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') {
      reported.push(message.text());
    }
  });
  page.on('pageerror', (error) => {
    reported.push(error.message);
  });
  await page.route('**/s/**', async (route) => {
    if (route.request().resourceType() !== 'document') {
      await route.continue();
      return;
    }
    await route.continue({
      headers: { ...route.request().headers(), 'content-security-policy': PAGE_POLICY },
    });
  });

  await page.goto(`/s/${SITE_SLUG}/media/${String(media)}`);
  const button = page.getByRole('button', { name: /Turn the model \(loads the 3D viewer, \d+ KB\)/ });
  await expect(button).toBeVisible();
  // The poster is on the page and the model's bytes are not.
  await expect(page.locator('model-viewer')).toBeHidden();
  expect(library, 'the viewer loaded before the reader asked').toEqual([]);

  const arriving = page.waitForResponse((response) =>
    response.url().includes('/model-viewer-umd.min.js'),
  );
  await button.click();
  expect((await arriving).status()).toBe(200);
  await expect(page.locator('model-viewer')).toBeVisible();
  // The facade marks the reader once the model itself has loaded, which is the
  // proof that the press downloaded the bytes and they decoded.
  await expect(page.locator('[data-model-reader]')).toHaveAttribute('data-model-loaded', '');
  expect(
    await page.evaluate(() => window.customElements.get('model-viewer') !== undefined),
  ).toBe(true);
  const violations = reported.filter((text) =>
    /content security policy|unsafe-eval|refused to/i.test(text),
  );
  expect(violations).toEqual([]);
});

test('a public item card names the kind of its first file', async ({ page, diagnostics }) => {
  const audio = await uploadItem(page.request, 'audio.mp3', 'audio/mpeg');
  const sites: unknown = await (await page.request.get(`/api/sites?slug=${SITE_SLUG}`)).json();
  const site = numberField(record(isArray(sites) ? sites[0] : sites, 'site'), 'o:id', 'site');
  const bareAnswer = await page.request.post('/api/items', {
    data: { 'o:is_public': true },
  });
  expect(bareAnswer.status(), await bareAnswer.text()).toBe(200);
  const bare = numberField(record(await bareAnswer.json(), 'item'), 'o:id', 'item');
  const attached = await page.request.post(`/api/sites/${String(site)}/items`, {
    data: { action: 'add', items: [audio, bare] },
  });
  expect(attached.status(), await attached.text()).toBe(200);

  await page.goto(`/s/${SITE_SLUG}/item`);
  if (process.env.KIND_CARDS_EVIDENCE === '1') {
    const prefix = process.env.KIND_CARDS_EVIDENCE_PREFIX ?? 'cards';
    const evidence = (name: string): string => join(REPO_ROOT, '.evidence', name);
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.screenshot({ path: evidence(`${prefix}-1280.png`), fullPage: true });
    await page.setViewportSize({ width: 375, height: 812 });
    await page.screenshot({ path: evidence(`${prefix}-375.png`), fullPage: true });
  }
  // A sound file has no picture, so its slot names the kind and carries the
  // server's kind for the matrix and for a style hook.
  const audioCard = itemCard(page, audio);
  await expect(audioCard).toHaveCount(1);
  await expect(audioCard.locator('.resource-kind')).toHaveText('Audio');
  await expect(audioCard.locator('img')).toHaveCount(0);
  expect(await audioCard.getAttribute('data-media-kind')).toBe('audio');

  // An item with no file differs from a sound file: it says "No file" and
  // carries no media kind at all.
  const bareCard = itemCard(page, bare);
  await expect(bareCard).toHaveCount(1);
  await expect(bareCard.locator('.resource-kind')).toHaveText('No file');
  expect(await bareCard.getAttribute('data-media-kind')).toBeNull();

  await expectClean(diagnostics, 'kind cards');
});

test('a video with captions offers each language as a WebVTT track', async ({ page, diagnostics }) => {
  const harness = readHarness();
  const key = `key_identity=${harness.keyIdentity}&key_credential=${harness.keyCredential}`;
  const item = await uploadItem(page.request, 'video.mp4', 'video/mp4');
  const media = await mediaIdOf(page.request, item);
  for (const [name, lang, type] of [
    ['captions.vtt', 'en', 'text/vtt'],
    ['captions.srt', 'fr', 'application/x-subrip'],
  ] as const) {
    const answer = await page.request.post(
      `/annotations/media/${String(media)}/tracks?lang=${lang}&${key}`,
      { headers: { 'content-type': type }, data: corpus(name) },
    );
    expect(answer.status(), await answer.text()).toBe(200);
  }

  await page.goto(`/s/${SITE_SLUG}/media/${String(media)}`);
  const video = page.locator('.media-render video').first();
  await expect(video).toBeVisible();
  const tracks = video.locator('track');
  await expect(tracks).toHaveCount(2);

  // The site locale is English, so English is the track the browser turns on,
  // and the label is the language's own name, not the site's word for it.
  const english = tracks.first();
  expect(await english.getAttribute('label')).toBe('English');
  expect(await english.getAttribute('srclang')).toBe('en');
  expect(await english.getAttribute('default')).not.toBeNull();
  expect(await tracks.nth(1).getAttribute('label')).toBe('Français');
  expect(await tracks.nth(1).getAttribute('srclang')).toBe('fr');

  // Every source is WebVTT the browser can read, whatever file it came from.
  for (const track of [english, tracks.nth(1)]) {
    const src = await track.getAttribute('src');
    expect(src).toContain('.vtt');
    const answer = await page.request.get(src ?? '');
    expect(answer.status()).toBe(200);
    expect(answer.headers()['content-type']).toMatch(/^text\/vtt/);
    expect(await answer.text()).toContain('WEBVTT');
    expect(await answer.text()).toContain('A red square, then a blue bar.');
  }

  if (process.env.CAPTION_EVIDENCE === '1') {
    await video.evaluate(async (element: HTMLVideoElement) => {
      const captions = element.textTracks[0];
      if (captions !== undefined) {
        captions.mode = 'showing';
      }
      element.currentTime = 0.2;
      await new Promise((done) => {
        setTimeout(done, 400);
      });
    });
    await page.screenshot({
      path: join(REPO_ROOT, '.evidence', 'captions-media-page.png'),
      fullPage: true,
    });
    await video.screenshot({
      path: join(REPO_ROOT, '.evidence', 'captions-on-frame.png'),
    });
  }

  await expectClean(diagnostics, 'captions');
});

/**
 * The derivative state a create answers before its preview exists. The list and
 * the show page read `o-module-romeka:preview`: `pending` says "Making preview"
 * where the row would otherwise look finished, and `failed` carries the reason
 * the tool gave. The route override stands in for a media whose worker has not
 * run yet, which the seeded install cannot leave behind on purpose.
 */
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

const withPreview = async (route: Route, preview: unknown): Promise<void> => {
  const response = await route.fetch();
  const body: unknown = await response.json();
  const row = isArray(body) ? body[0] : body;
  if (isRecord(row)) {
    row['o-module-romeka:preview'] = preview;
    row['o:thumbnail_urls'] = { large: null, medium: null, square: null };
    row['thumbnail_display_urls'] = { large: null, medium: null, square: null };
  }
  await route.fulfill({ response, json: body });
};

test('a pending preview says so in the media list', async ({ page, diagnostics }) => {
  const evidence = process.env.DERIVATIVE_EVIDENCE === '1';
  let preview: unknown = null;
  await page.route(/\/api\/media\?/, async (route) => {
    await withPreview(route, preview);
  });
  await page.goto('/#/media');
  await expect(page.locator('tbody tr').first()).toBeVisible();
  if (evidence) {
    await page.screenshot({
      path: join(REPO_ROOT, '.evidence', 'before-media-list.png'),
      fullPage: true,
    });
  }

  preview = { state: 'pending' };
  await page.reload();
  await expect(page.locator('.media-preview-state').first()).toHaveText('Making preview');
  if (evidence) {
    await page.screenshot({
      path: join(REPO_ROOT, '.evidence', 'after-media-list-pending.png'),
      fullPage: true,
    });
  }
  await expectClean(diagnostics, 'media list with a pending preview');
});

test('a failed preview carries its reason on the media page', async ({ page, diagnostics }) => {
  const reason = 'the pdftoppm command is not on PATH';
  await page.route(/\/api\/media\/\d+(\?|$)/, async (route) => {
    await withPreview(route, { state: 'failed', reason });
  });
  await page.goto('/#/media');
  await page.getByRole('link', { name: MEDIA_FILE }).click();
  await expect(page.getByText(`The preview could not be made: ${reason}`)).toBeVisible();
  if (process.env.DERIVATIVE_EVIDENCE === '1') {
    await page.screenshot({
      path: join(REPO_ROOT, '.evidence', 'after-media-page-failed.png'),
      fullPage: true,
    });
  }
  await expectClean(diagnostics, 'media page with a failed preview');
});
