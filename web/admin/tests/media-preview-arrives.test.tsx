/**
 * A media page opened right after the upload: the worker is still making the
 * preview, and the page reads the media again until the preview settles.
 */
import { act, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isRecord } from '../src/api/parse';
import { MediaPage } from '../src/pages/media/page';
import { loadFixture } from './loadFixture';
import { installFetch, jsonResponse, route, urlsFor } from './stub';

const MEDIA = '/api/media/951';
const PICTURE = 'http://localhost/files/large/951.jpg';

type State = 'pending' | 'ready' | 'failed';

/** A PDF as the server answers it: the first page is a file only once it is ready. */
const pdf = (state: State): Record<string, unknown> => {
  const fixture = loadFixture('media-951.json');
  if (!isRecord(fixture)) {
    throw new Error('expected a media fixture');
  }
  return {
    ...fixture,
    'o:media_type': 'application/pdf',
    'o:original_url': 'http://localhost/files/original/951.pdf',
    'o:thumbnail_urls': state === 'ready' ? { large: PICTURE } : [],
    'o-module-romeka:preview': { state, ...(state === 'failed' ? { reason: 'no pages' } : {}) },
  };
};

/** Opens the page; each read of the media answers the next state, then the last one again. */
const open = async (states: readonly [State, ...State[]]) => {
  let reads = 0;
  const fetchMock = installFetch(
    route({
      [MEDIA]: () => {
        const state = states[Math.min(reads, states.length - 1)] ?? states[0];
        reads += 1;
        return jsonResponse(pdf(state));
      },
    }),
  );
  const view = render(<MediaPage param="951" rest={['951']} />);
  await screen.findByText('Making preview');
  return { ...view, reads: () => urlsFor(fetchMock, MEDIA).length };
};

/** Half a second at a time: React applies what a step answered when its act ends. */
const tick = async (ms: number): Promise<void> => {
  for (let passed = 0; passed < ms; passed += 500) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });
  }
};

const picture = (): Element | null => document.querySelector(`.media-stage img[src="${PICTURE}"]`);

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
});

afterEach(() => {
  vi.useRealTimers();
});

describe('a media opened before its preview is made', () => {
  it('shows_the_picture_with_no_reload_and_then_stops_reading', async () => {
    const page = await open(['pending', 'pending', 'ready']);
    expect(picture()).toBeNull();

    await tick(10_000);
    await vi.waitFor(() => {
      expect(picture()).not.toBeNull();
    });
    expect(screen.queryByText('Making preview')).toBeNull();
    expect(page.reads()).toBe(3);

    await tick(60_000);
    expect(page.reads()).toBe(3);
  });

  it('says_why_a_preview_failed_and_then_stops_reading', async () => {
    const page = await open(['pending', 'failed']);

    await tick(60_000);
    expect(screen.getByText('The preview could not be made: no pages')).toBeInTheDocument();
    expect(page.reads()).toBe(2);
  });

  it('stops_reading_when_the_page_is_left', async () => {
    const page = await open(['pending']);
    await tick(10_000);
    const before = page.reads();
    expect(before).toBeGreaterThan(1);

    page.unmount();
    await tick(60_000);
    expect(page.reads()).toBe(before);
  });
});
