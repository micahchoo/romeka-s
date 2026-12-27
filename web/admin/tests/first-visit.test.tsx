/**
 * The first visit to a screen, whose chunk and message table are still to come.
 *
 * React holds a Suspense boundary that showed its fallback for 300 ms before it
 * shows the content (`FALLBACK_THROTTLE_MS`), and it does the holding with
 * `setTimeout`. These tests render with a copy of react-dom whose clock stands
 * still and whose timers never fire, so a view that waits for that hold never
 * appears, however fast or slow the machine is.
 */
import { createRequire } from 'node:module';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import type { ReactNode } from 'react';
import type { Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LOCALE_STORAGE } from '../src/i18n';
import { loadFixture } from './loadFixture';
import { installFetch, jsonResponse, listResponse, meJson } from './stub';
import type { Handler } from './stub';

type ReactDomClient = typeof import('react-dom/client');

const require = createRequire(import.meta.url);
const loadClient: (id: string) => ReactDomClient = require;

/** react-dom reads `setTimeout` once, when it loads, so the copy loads with a stub in place. */
const stillReactDom = (): ReactDomClient => {
  const entry = require.resolve('react-dom/client');
  const cached = Object.keys(require.cache).filter(
    (file) => file === entry || /react-dom-client\.[a-z]+\.js$/.test(file),
  );
  const kept = cached.map((file) => [file, require.cache[file]] as const);
  for (const file of cached) {
    Reflect.deleteProperty(require.cache, file);
  }
  vi.stubGlobal('setTimeout', () => 0);
  try {
    return loadClient('react-dom/client');
  } finally {
    vi.unstubAllGlobals();
    for (const [file, module] of kept) {
      require.cache[file] = module;
    }
  }
};

const reactDom = stillReactDom();

const LISTS: Readonly<Record<string, string>> = {
  '/api/data_types': 'data-types-page.json',
  '/api/items': 'items-page.json',
  '/api/jobs': 'jobs-page.json',
  '/api/media': 'media-page-kinds.json',
  '/api/properties': 'properties-page.json',
  '/api/resource_classes': 'resource-classes-page.json',
  '/api/site_pages': 'site-page-1.json',
  '/api/users': 'users-page.json',
  '/api/vocabularies': 'vocabularies-page.json',
};

const RECORDS: Readonly<Record<string, string>> = {
  '/api/items/1': 'item-1.json',
  '/api/sites/1': 'site-admin.json',
};

/** The fixtures behind the views below; every other read is refused, which each view survives. */
const answers =
  (locale: string): Handler =>
  (url) => {
    if (url.pathname === '/api/me') {
      return jsonResponse({ ...meJson(), 'o:admin_locale': locale });
    }
    const list = LISTS[url.pathname];
    if (list !== undefined) {
      const rows = loadFixture(list);
      return listResponse(Array.isArray(rows) ? rows : [rows], 2);
    }
    const record = RECORDS[url.pathname];
    return record === undefined
      ? jsonResponse({ errors: { error: 'offline' } }, { status: 503 })
      : jsonResponse(loadFixture(record));
  };

let root: Root | null = null;
let container: HTMLElement;

const render = (node: ReactNode): void => {
  root = reactDom.createRoot(container);
  root.render(node);
};

/** The shell with every chunk still to load, open at `hash`. */
const open = async (hash: string, locale = 'en'): Promise<void> => {
  window.location.hash = hash;
  installFetch(answers(locale));
  // As `main.tsx` does: the stored locale is active before the first render. A
  // locale that only `/api/me` names can arrive under a view already on screen,
  // whose next table then suspends the shell's boundary, which is another wait.
  window.localStorage.setItem(LOCALE_STORAGE, locale);
  const [{ Shell }, { restoreLocale }] = await Promise.all([
    import('../src/app/shell'),
    import('../src/i18n'),
  ]);
  await restoreLocale();
  render(<Shell />);
};

const go = (hash: string): void => {
  window.location.hash = hash;
};

/** Holds a page's chunk until the test lets it through. */
const heldChunk = (): { readonly wait: Promise<void>; readonly arrive: () => void } => {
  let arrive = (): void => undefined;
  const wait = new Promise<void>((resolve) => {
    arrive = resolve;
  });
  return {
    wait,
    arrive: () => {
      arrive();
    },
  };
};

const actEnvironment: unknown = Reflect.get(globalThis, 'IS_REACT_ACT_ENVIRONMENT');

beforeEach(() => {
  // act() shows suspended content at once, which is the wait under test.
  Reflect.set(globalThis, 'IS_REACT_ACT_ENVIRONMENT', false);
  vi.spyOn(performance, 'now').mockReturnValue(performance.now());
  vi.resetModules();
  container = document.createElement('div');
  document.body.append(container);
});

afterEach(() => {
  root?.unmount();
  root = null;
  container.remove();
  vi.restoreAllMocks();
  vi.doUnmock('../src/pages/jobs/page');
  vi.doUnmock('../src/pages/system/page');
  vi.doUnmock('../src/pages/trash/confirm');
  vi.doUnmock('../src/pages/items/history');
  vi.doUnmock('../src/pages/items/bulk/panel');
  Reflect.set(globalThis, 'IS_REACT_ACT_ENVIRONMENT', actEnvironment);
  window.localStorage.clear();
  window.location.hash = '';
});

describe('a first visit shows the view as soon as its chunk is in', () => {
  it('from_another_page', async () => {
    await open('#/users');
    await screen.findByRole('link', { name: 'Ada Lovelace' });
    go('#/jobs');
    expect(await screen.findByRole('columnheader', { name: 'Started' })).toBeInTheDocument();
  });

  it('with_a_message_table_that_is_not_english', async () => {
    await open('#/users', 'hi');
    await screen.findByRole('link', { name: 'Ada Lovelace' });
    go('#/jobs');
    expect(await screen.findByRole('columnheader', { name: 'शुरू किया' })).toBeInTheDocument();
  });

  it('from_an_item_back_to_the_list_it_never_opened', async () => {
    await open('#/items/1');
    await screen.findByRole('heading', { name: 'Fixture Item One' });
    go('#/items');
    expect(await screen.findByRole('link', { name: 'Fixture Item One' })).toBeInTheDocument();
  });

  it('from_a_cold_link_to_a_site_tab', async () => {
    await open('#/sites/1/navigation');
    expect(await screen.findByRole('list', { name: 'Menu links' })).toBeInTheDocument();
  });

  it('from_one_site_tab_to_another', async () => {
    await open('#/sites/1/navigation');
    await screen.findByRole('list', { name: 'Menu links' });
    go('#/sites/1/users');
    expect(await screen.findByRole('columnheader', { name: 'Role' })).toBeInTheDocument();
  });
});

describe('while a chunk is on its way', () => {
  const holdJobs = (): (() => void) => {
    const chunk = heldChunk();
    vi.doMock('../src/pages/jobs/page', async (original) => {
      await chunk.wait;
      return original();
    });
    return chunk.arrive;
  };

  it('the_heading_and_a_loading_line_stand_in_for_the_view', async () => {
    const arrive = holdJobs();
    await open('#/users');
    await screen.findByRole('link', { name: 'Ada Lovelace' });
    go('#/jobs');

    expect(await screen.findByRole('heading', { level: 1, name: 'Jobs' })).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Loading page');
    expect(screen.queryByRole('link', { name: 'Ada Lovelace' })).toBeNull();

    arrive();
    expect(await screen.findByRole('columnheader', { name: 'Started' })).toBeInTheDocument();
  });

  it('another_page_opens_without_waiting_for_it', async () => {
    const arrive = holdJobs();
    await open('#/jobs');
    await screen.findByRole('heading', { level: 1, name: 'Jobs' });
    go('#/users');
    expect(await screen.findByRole('link', { name: 'Ada Lovelace' })).toBeInTheDocument();

    arrive();
    await vi.dynamicImportSettled();
    expect(screen.getByRole('link', { name: 'Ada Lovelace' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: 'Started' })).toBeNull();
  });
});

describe('a chunk that fails', () => {
  it('shows_the_error_and_leaves_the_other_pages_open', async () => {
    vi.doMock('../src/pages/system/page', () => {
      throw new Error('chunk offline');
    });
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await open('#/system');
    const failed = 'This page could not load. Check the connection, then reload.';
    expect(await screen.findByText(failed)).toBeInTheDocument();

    go('#/users');
    expect(await screen.findByRole('link', { name: 'Ada Lovelace' })).toBeInTheDocument();
    expect(screen.queryByText(failed)).toBeNull();

    go('#/system');
    expect(await screen.findByText(failed)).toBeInTheDocument();
  });
});

describe('the first opening of a panel inside a view', () => {
  const press = async (name: string): Promise<HTMLElement> => {
    const button = await screen.findByRole('button', { name });
    fireEvent.click(button);
    return button;
  };
  /** Opens History; what it answers stands in the fold it returns. */
  const openHistory = async (): Promise<HTMLElement> => {
    const heading = await screen.findByRole('heading', { name: 'History' });
    const fold = heading.closest('details');
    if (fold === null) {
      throw new Error('expected the History fold');
    }
    fold.open = true;
    return fold;
  };
  /** Holds one panel's chunk until the test lets it through. */
  const hold = (path: string): (() => void) => {
    const chunk = heldChunk();
    vi.doMock(path, async (original) => {
      await chunk.wait;
      return original();
    });
    return chunk.arrive;
  };

  it.each([
    ['the_delete_question', 'Delete this item', 'Cancel'],
    ['adding_media', 'Add media', 'Choose files'],
  ])('%s_on_an_item', async (_, opener, control) => {
    await open('#/items/1');
    await press(opener);
    expect(await screen.findByRole('button', { name: control })).toBeInTheDocument();
  });

  it('a_file_in_the_viewer', async () => {
    await open('#/items/1');
    await waitFor(() => {
      expect(document.querySelector('[data-preview-for]')).not.toBeNull();
    });
    const card = document.querySelector('[data-preview-for]');
    if (card === null) {
      throw new Error('expected a media card');
    }
    fireEvent.click(card);
    await waitFor(() => {
      expect(document.querySelector('.media-viewer-stage img')).not.toBeNull();
    });
  });

  it('the_history_of_an_item', async () => {
    await open('#/items/1');
    const fold = await openHistory();
    expect(await within(fold).findByText(/offline/)).toBeInTheDocument();
  });

  it('changing_items', async () => {
    await open('#/items');
    await screen.findByRole('link', { name: 'Fixture Item One' });
    await press('Change items…');
    expect(await screen.findByRole('searchbox', { name: 'Change the values of a field' })).toBeInTheDocument();
  });

  it('a_panel_whose_message_table_is_not_english', async () => {
    await open('#/items', 'hi');
    await screen.findByRole('link', { name: 'Fixture Item One' });
    await press('आइटम बदलें…');
    expect(await screen.findByRole('region', { name: 'आइटम बदलें' })).toBeInTheDocument();
  });

  it('a_panel_does_not_wait_for_a_slower_one', async () => {
    const arrive = hold('../src/pages/items/history');
    await open('#/items/1');
    const fold = await openHistory();
    await press('Delete this item');
    expect(await screen.findByRole('button', { name: 'Cancel' })).toBeInTheDocument();
    expect(within(fold).queryByText(/offline/)).toBeNull();

    arrive();
    expect(await within(fold).findByText(/offline/)).toBeInTheDocument();
  });

  it('a_panel_closed_while_it_loads_stays_closed_and_opens_again', async () => {
    const arrive = hold('../src/pages/items/bulk/panel');
    await open('#/items');
    await screen.findByRole('link', { name: 'Fixture Item One' });
    const opener = await press('Change items…');
    expect(await screen.findByText('Opening…')).toBeInTheDocument();
    fireEvent.click(opener);
    await waitFor(() => {
      expect(screen.queryByText('Opening…')).toBeNull();
    });
    arrive();
    await vi.dynamicImportSettled();
    expect(screen.queryByRole('region', { name: 'Change items' })).toBeNull();
    fireEvent.click(opener);
    expect(await screen.findByRole('region', { name: 'Change items' })).toBeInTheDocument();
  });

  it('a_panel_that_failed_says_so_in_its_place_and_opens_when_asked_again', async () => {
    let offline = true;
    vi.doMock('../src/pages/trash/confirm', async (original) => {
      if (offline) {
        throw new Error('chunk offline');
      }
      return original();
    });
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await open('#/items/1');
    await press('Delete this item');
    expect(await screen.findByText(/^This part did not load\./)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Edit this item' })).toBeInTheDocument();
    offline = false;
    // Another panel of the page may have its own "Try again".
    const notice = (await screen.findByText(/^This part did not load/)).closest<HTMLElement>('[role="alert"]');
    if (notice === null) {
      throw new Error('expected the notice to be an alert');
    }
    fireEvent.click(within(notice).getByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('button', { name: 'Cancel' })).toBeInTheDocument();
  });
});
