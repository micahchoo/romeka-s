/**
 * A media page opened right after the upload: the worker is still making the
 * preview, and the page reads the media again until the preview settles.
 */
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isRecord } from '../src/api/parse';
import { MediaPage } from '../src/pages/media/page';
import { loadFixture } from './loadFixture';
import { installFetch, jsonResponse, requestUrl, route, urlsFor } from './stub';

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

const NOTES = '/annotations/media/951/';

const container = (surface: string): Response =>
  jsonResponse(
    { total: 0, first: { type: 'AnnotationPage', items: [] } },
    {
      headers: {
        'Romeka-Surface': surface,
        'Romeka-Canvas': 'http://localhost/iiif/3/item/1/canvas/951',
        Allow: 'GET, HEAD, POST, OPTIONS',
      },
    },
  );

const IMAGE = 'image; width=80; height=120; service="http://localhost/iiif/image/3/951"';

/** Opens a picture whose preview is made by the second read of the media. */
const openPicture = (notes: (state: State) => Promise<Response>): void => {
  let reads = 0;
  const answer = route({
    [MEDIA]: () => {
      reads += 1;
      return jsonResponse({ ...pdf(reads === 1 ? 'pending' : 'ready'), 'o:media_type': 'image/jpeg' });
    },
  });
  vi.stubGlobal('fetch', (input: RequestInfo | URL, init?: RequestInit) => {
    const url = requestUrl(input);
    return url.pathname === NOTES ? notes(reads < 2 ? 'pending' : 'ready') : Promise.resolve(answer(url, init));
  });
  render(<MediaPage param="951" rest={['951']} />);
};

describe('the notes of a picture opened before its preview is made', () => {
  it('get_the_region_tools_with_no_reload_and_keep_the_open_note', async () => {
    openPicture((state) => Promise.resolve(container(state === 'pending' ? 'whole' : IMAGE)));
    fireEvent.click(await screen.findByRole('button', { name: 'Add a note about this file' }));
    fireEvent.change(await screen.findByLabelText('Note'), { target: { value: 'Typed, not saved' } });
    expect(screen.queryByRole('button', { name: 'Rectangle' })).toBeNull();

    await tick(2_000);

    expect(await screen.findByRole('button', { name: 'Rectangle' })).toBeInTheDocument();
    expect(screen.getByLabelText('Note')).toHaveValue('Typed, not saved');
  });

  it('keep_the_region_tools_when_the_first_answer_comes_last', async () => {
    let late: (answer: Response) => void = () => undefined;
    openPicture((state) =>
      state === 'pending'
        ? new Promise((answer) => {
            late = answer;
          })
        : Promise.resolve(container(IMAGE)),
    );
    await screen.findByText('Making preview');
    await tick(2_000);
    await screen.findByRole('button', { name: 'Rectangle' });

    await act(async () => {
      late(container('whole'));
      await Promise.resolve();
    });
    await tick(500);

    expect(screen.getByRole('button', { name: 'Rectangle' })).toBeInTheDocument();
  });
});
