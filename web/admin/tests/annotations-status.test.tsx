/**
 * The notes panel's status line. A message clears after two seconds, and its
 * timer must not clear the message that took its place.
 *
 * React cleans up an effect in a later task than the commit that replaced it, so
 * an old timer can come due between the two. The test makes it come due there: it
 * holds the message timers and runs the first one when the second message is drawn.
 */
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { parseMedia } from '../src/api/media';
import { MediaNotes } from '../src/pages/media/annotations/panel';
import { loadFixture } from './loadFixture';
import { installFetch, jsonResponse, noContent } from './stub';

const STATUS_MS = 2000;
const NOTE = '/annotations/7';
const CANVAS = 'http://localhost/iiif/3/item/1/canvas/1';

const note = {
  '@context': 'http://www.w3.org/ns/anno.jsonld',
  id: `http://localhost${NOTE}`,
  type: 'Annotation',
  motivation: 'commenting',
  body: { type: 'TextualBody', value: 'Foxed throughout.', format: 'text/plain', language: 'en' },
  target: CANVAS,
};

const firstMedia = (): unknown => {
  const page = loadFixture('media-page-live.json');
  return Array.isArray(page) ? page[0] : undefined;
};

/** One media with one note, until the note is deleted. */
const serve = (): void => {
  let notes = [note];
  installFetch((url, init) => {
    if (url.pathname !== NOTE) {
      return jsonResponse(
        { total: notes.length, first: { type: 'AnnotationPage', items: notes } },
        {
          headers: {
            'Romeka-Surface': 'whole',
            'Romeka-Canvas': CANVAS,
            Allow: 'GET, HEAD, POST, OPTIONS',
          },
        },
      );
    }
    if (init?.method === 'DELETE') {
      notes = [];
      return noContent();
    }
    return jsonResponse(note, { headers: { ETag: '"r1"' } });
  });
};

/** Holds each message timer, so the test says when it comes due. */
const holdStatusTimers = (): Map<unknown, () => void> => {
  const held = new Map<unknown, () => void>();
  const { setTimeout: set, clearTimeout: clear } = globalThis;
  vi.stubGlobal('setTimeout', (run: () => void, ms?: number) => {
    const id = set(ms === STATUS_MS ? () => undefined : run, ms);
    if (ms === STATUS_MS) {
      held.set(id, run);
    }
    return id;
  });
  vi.stubGlobal('clearTimeout', (id: ReturnType<typeof setTimeout>) => {
    held.delete(id);
    clear(id);
  });
  return held;
};

const statusText = (): string | null =>
  document.querySelector('.media-notes-status')?.textContent ?? null;

it('keeps a message when the timer of the one before it comes due late', async () => {
  serve();
  const held = holdStatusTimers();
  render(<MediaNotes media={parseMedia(firstMedia(), [])} />);

  fireEvent.click(await screen.findByRole('button', { name: /Foxed throughout/ }));
  fireEvent.click(await screen.findByRole('button', { name: 'Save' }));
  expect(statusText()).toBe('No changes.');
  const [first] = [...held.values()];
  if (first === undefined) {
    throw new Error('the first message set no timer');
  }

  let ranLate = false;
  const observer = new MutationObserver(() => {
    if (!ranLate && statusText() === 'Deleted.') {
      ranLate = true;
      first();
    }
  });
  observer.observe(document.body, { childList: true, subtree: true, characterData: true });

  fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
  fireEvent.click(screen.getByRole('button', { name: 'Delete this note' }));
  await screen.findByText('No notes yet.');
  await waitFor(() => {
    expect(ranLate).toBe(true);
  });
  observer.disconnect();
  expect(statusText()).toBe('Deleted.');

  // Its own timer still clears it.
  await waitFor(() => {
    expect([...held.values()]).not.toContain(first);
  });
  act(() => {
    for (const run of [...held.values()]) {
      run();
    }
  });
  expect(statusText()).toBeNull();
});
