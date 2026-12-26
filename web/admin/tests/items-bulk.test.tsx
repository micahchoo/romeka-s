/**
 * The Items list's bulk change panel, through the real typed client and parsers: a stubbed fetch
 * plays the bulk routes with the answers `crates/omeka-cli/tests/bulk_wire.rs` recorded.
 */
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { brandId } from '../src/api/parse';
import { setSession } from '../src/api/session';
import type { User } from '../src/api/types';
import { ItemsList } from '../src/pages/items/list';
import { soon } from './clock';
import { loadFixture } from './loadFixture';

const OPTION_FIXTURES: Readonly<Record<string, string>> = {
  '/api/users': 'users-page.json',
  '/api/resource_classes': 'resource-classes-page.json',
  '/api/item_sets': 'item-sets-page.json',
  '/api/resource_templates': 'resource-templates-page.json',
  '/api/sites': 'sites-page.json',
  '/api/properties': 'properties-page.json',
};

const json = (body: unknown, status = 200, headers: Record<string, string> = {}): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...headers } });

const asObject = (value: unknown): Record<string, unknown> => {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error('expected an object');
  }
  return Object.fromEntries(Object.entries(value));
};

const done = asObject(loadFixture('bulk/run-done.json'));
const running = { ...done, status: 'running', counts: { ...asObject(done['counts']), pending: 2, done: 1 } };

/** A read of the run that the server does not answer. */
const OFFLINE = 'offline';

interface Sent {
  readonly method: string;
  readonly path: string;
  readonly body: unknown;
}

/**
 * The list and option routes from the fixtures, and the bulk routes from `bulk`, which answers
 * each run read with the next of `reads` (the last one again once they run out).
 */
const installServer = (reads: readonly unknown[], previewFixture = 'bulk/preview.json'): Sent[] => {
  const sent: Sent[] = [];
  let read = 0;
  const handle = (method: string, path: string): Response => {
    if (path === '/api/items') {
      return json(loadFixture('items-page.json'), 200, { 'Omeka-S-Total-Results': '60' });
    }
    const fixture = OPTION_FIXTURES[path];
    if (fixture !== undefined) {
      return json(loadFixture(fixture));
    }
    if (path === '/api/romeka/bulk') {
      return method === 'POST' ? json(loadFixture(previewFixture), 201) : json(loadFixture('bulk/runs.json'));
    }
    if (path === '/api/romeka/bulk/1/run' || path === '/api/romeka/bulk/1/undo') {
      return json({ jobId: 1 });
    }
    if (path === '/api/romeka/bulk/1/stop') {
      return json({});
    }
    if (path === '/api/romeka/bulk/1/undo/preview') {
      return json(loadFixture('bulk/undo-preview.json'));
    }
    if (path === '/api/romeka/bulk/1') {
      const answer = reads[Math.min(read, reads.length - 1)];
      read += 1;
      return answer === OFFLINE ? json({ errors: { error: 'offline' } }, 503) : json(answer);
    }
    return json({ errors: { error: `Unexpected request to ${path}` } }, 404);
  };
  vi.stubGlobal(
    'fetch',
    vi.fn<typeof fetch>((input, init) => {
      const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url, window.location.href);
      const method = init?.method ?? 'GET';
      const body: unknown = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
      sent.push({ method, path: url.pathname, body });
      return Promise.resolve(handle(method, url.pathname));
    }),
  );
  return sent;
};

const editor: User = {
  id: brandId<'UserId'>(1),
  apiUrl: 'http://localhost/api/users/1',
  types: ['o:User'],
  name: 'Editor',
  email: 'editor@example.com',
  created: '2026-10-16T09:00:00+00:00',
  role: 'editor',
  isActive: true,
  localeSetting: null,
  lessons: { hidden: false, seen: [] },
  savedLists: [],
  adminLocale: null,
};

const openList = async (): Promise<void> => {
  window.history.replaceState(null, '', '/#/items');
  render(<ItemsList />);
  await screen.findByRole('link', { name: 'Fixture Item One' });
};

const itemReads = (sent: readonly Sent[]): number => sent.filter((entry) => entry.path === '/api/items').length;

describe('items bulk change', () => {
  beforeEach(() => {
    window.localStorage.clear();
    setSession(editor);
  });

  afterEach(() => {
    setSession(null);
  });

  it('previews, applies, shows progress and the end, and reads the list again', async () => {
    const sent = installServer([running, done]);
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Change items…' }));
    const panel = await screen.findByRole('region', { name: 'Change items' });
    expect(within(panel).getByRole('radio', { name: 'All 60 items' })).toBeChecked();

    fireEvent.change(within(panel).getByRole('combobox', { name: 'Visibility' }), { target: { value: 'private' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Preview' }));

    expect(await within(panel).findByText('3 items will change.')).toBeInTheDocument();
    const preview = sent.find((entry) => entry.method === 'POST' && entry.path === '/api/romeka/bulk');
    expect(preview?.body).toEqual({ query: {}, change: { kind: 'edit', isPublic: false } });
    const anna = within(panel).getByRole('row', { name: /Letter to Anna/ });
    const [was, will] = within(anna).getAllByRole('cell');
    expect(was).toHaveTextContent('Public');
    expect(will).toHaveTextContent('Private');

    const before = itemReads(sent);
    fireEvent.click(within(panel).getByRole('button', { name: 'Apply' }));
    const progress = await within(panel).findByRole('progressbar', { name: 'Changing items: 1 of 3' });
    expect(progress).toHaveAttribute('value', '1');
    expect(within(panel).getByText('You can leave this page; the change keeps running.')).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Stop' })).toBeInTheDocument();

    expect(await within(panel).findByText('2 items changed.', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(within(panel).getByText(/This item is no longer in Omeka\./)).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Undo' })).toBeInTheDocument();
    await waitFor(() => {
      expect(itemReads(sent)).toBe(before + 1);
    });
  });

  it('adds a value to a field in words, and previews each changed field before and after', async () => {
    const sent = installServer([], 'bulk/preview-values.json');
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Change items…' }));
    const panel = await screen.findByRole('region', { name: 'Change items' });
    const values = await within(panel).findByRole('group', { name: 'Values' });

    fireEvent.change(await within(values).findByRole('searchbox', { name: 'Change the values of a field' }), {
      target: { value: 'description' },
    });
    fireEvent.click(within(values).getByRole('button', { name: /dcterms:description/ }));
    expect(within(values).getByRole('combobox', { name: 'What to do' })).toHaveValue('add');
    const add = within(values).getByRole('button', { name: 'Add this change' });
    expect(add).toBeDisabled();
    fireEvent.change(within(values).getByRole('textbox', { name: 'Text' }), { target: { value: 'Maps' } });
    fireEvent.change(within(values).getByRole('textbox', { name: 'Language (optional), like en or es' }), {
      target: { value: 'en' },
    });
    fireEvent.click(add);
    expect(within(values).getByRole('listitem')).toHaveTextContent('Description: add “Maps” (en)');

    fireEvent.click(within(panel).getByRole('button', { name: 'Preview' }));
    expect(await within(panel).findByText('1 item will change.')).toBeInTheDocument();
    const preview = sent.find((entry) => entry.method === 'POST' && entry.path === '/api/romeka/bulk');
    expect(preview?.body).toEqual({
      query: {},
      change: {
        kind: 'edit',
        values: [{ op: 'add', property: 4, isPublic: true, value: { type: 'literal', text: 'Maps', lang: 'en' } }],
      },
    });
    const anna = within(panel).getByRole('row', { name: /Letter to Anna/ });
    const [was, will] = within(anna).getAllByRole('cell');
    expect(was).toHaveTextContent('Subject: no value');
    expect(will).toHaveTextContent('Subject: “Maps” (en), private, “Harbour”, “Harbour photograph”');
  });

  it('holds Preview while the Values form has a change the person has not added, and keeps its input', async () => {
    const sent = installServer([]);
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Change items…' }));
    const panel = await screen.findByRole('region', { name: 'Change items' });
    fireEvent.change(within(panel).getByRole('combobox', { name: 'Visibility' }), { target: { value: 'private' } });
    const preview = within(panel).getByRole('button', { name: 'Preview' });
    expect(preview).toBeEnabled();

    const values = await within(panel).findByRole('group', { name: 'Values' });
    fireEvent.change(await within(values).findByRole('searchbox', { name: 'Change the values of a field' }), {
      target: { value: 'description' },
    });
    fireEvent.click(within(values).getByRole('button', { name: /dcterms:description/ }));
    fireEvent.change(within(values).getByRole('textbox', { name: 'Text' }), { target: { value: 'Maps' } });

    expect(preview).toBeDisabled();
    expect(within(panel).getByText('Add this change or clear it first.')).toBeInTheDocument();
    fireEvent.submit(preview);
    expect(sent.some((entry) => entry.method === 'POST' && entry.path === '/api/romeka/bulk')).toBe(false);
    expect(within(values).getByRole('textbox', { name: 'Text' })).toHaveValue('Maps');

    fireEvent.click(within(values).getByRole('button', { name: 'Clear this change' }));
    expect(within(values).queryByRole('textbox', { name: 'Text' })).not.toBeInTheDocument();
    expect(preview).toBeEnabled();
    fireEvent.submit(preview);
    await within(panel).findByText('3 items will change.');
    const body = sent.find((entry) => entry.method === 'POST' && entry.path === '/api/romeka/bulk')?.body;
    expect(body).toEqual({ query: {}, change: { kind: 'edit', isPublic: false } });
  });

  it('undoes a recent change, keeping an item edited since unless the person ticks it', async () => {
    const sent = installServer([loadFixture('bulk/run-partly-undone.json')]);
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Recent bulk changes' }));
    const panel = await screen.findByRole('region', { name: 'Recent bulk changes' });
    const row = await within(panel).findByRole('row', { name: /Private/ });
    expect(within(row).getByText('Done')).toBeInTheDocument();
    expect(within(row).getByText('2 of 3')).toBeInTheDocument();

    fireEvent.click(within(row).getByRole('button', { name: 'Undo' }));
    expect(await within(panel).findByText('Undo puts 1 item back as it was before this change.')).toBeInTheDocument();
    expect(within(panel).getByText('1 item was edited after this change. Undo leaves it as it is:')).toBeInTheDocument();
    expect(within(panel).getByRole('link', { name: 'Item 3' })).toHaveAttribute('href', '#/items/3');
    const force = within(panel).getByRole('checkbox', { name: 'Restore these too' });
    expect(force).not.toBeChecked();

    fireEvent.click(within(panel).getByRole('button', { name: 'Undo the change' }));
    expect(await within(panel).findByText(/Back as they were: 1\./)).toBeInTheDocument();
    const undo = sent.find((entry) => entry.path === '/api/romeka/bulk/1/undo');
    expect(undo?.body).toEqual({ force: false });
  });

  it('names the items an undo left because the person who asked may not edit them', async () => {
    const partly = asObject(loadFixture('bulk/run-partly-undone.json'));
    const message = 'The person who asked for the undo may not edit this item, so the undo left it as it is.';
    installServer([{ ...partly, failures: [{ item: 5, reason: 'undoDenied', message }] }]);
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Recent bulk changes' }));
    const panel = await screen.findByRole('region', { name: 'Recent bulk changes' });
    const row = await within(panel).findByRole('row', { name: /Private/ });
    fireEvent.click(within(row).getByRole('button', { name: 'Undo' }));
    fireEvent.click(await within(panel).findByRole('button', { name: 'Undo the change' }));

    expect(await within(panel).findByText(/Back as they were: 1\./)).toBeInTheDocument();
    expect(within(panel).getByText('Not put back:')).toBeInTheDocument();
    expect(within(panel).getByRole('link', { name: 'Item 5' })).toHaveAttribute('href', '#/items/5');
    expect(within(panel).getByText(/may not edit this item, so the undo left it as it is\./)).toBeInTheDocument();
  });

  it('a researcher sees no way to change items in bulk', async () => {
    setSession({ ...editor, role: 'researcher' });
    installServer([]);
    await openList();
    expect(screen.queryByRole('button', { name: 'Change items…' })).not.toBeInTheDocument();
  });
});

describe('watching a bulk change', () => {
  beforeEach(() => {
    window.localStorage.clear();
    setSession(editor);
  });

  afterEach(() => {
    vi.useRealTimers();
    setSession(null);
  });

  /** In steps, because `act` holds each render, and so the next wait, until its step ends. */
  const pass = async (ms: number): Promise<void> => {
    for (let passed = 0; passed < ms; passed += 50) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(50);
      });
    }
  };
  const runReads = (sent: readonly Sent[]): number => sent.filter((entry) => entry.path === '/api/romeka/bulk/1').length;

  /**
   * Makes every item private, up to the first look at the run, which `reads` answers. The clock is
   * held from Apply on, so the next look waits for `pass`.
   */
  const start = async (reads: readonly unknown[]): Promise<{ readonly panel: HTMLElement; readonly sent: Sent[] }> => {
    const sent = installServer(reads);
    await openList();
    fireEvent.click(screen.getByRole('button', { name: 'Change items…' }));
    const panel = await screen.findByRole('region', { name: 'Change items' });
    fireEvent.change(within(panel).getByRole('combobox', { name: 'Visibility' }), { target: { value: 'private' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Preview' }));
    const apply = await within(panel).findByRole('button', { name: 'Apply' });
    apply.focus();
    vi.useFakeTimers();
    fireEvent.click(apply);
    await soon(() => within(panel).queryByRole('button', { name: 'Stop' }));
    return { panel, sent };
  };

  it('shows the end of a small change as soon as it is over', async () => {
    const { panel } = await start([running, done]);
    await pass(100);
    expect(within(panel).getByText('2 items changed.')).toBeInTheDocument();
  });

  it('reads a long change every 2 seconds', async () => {
    const { sent } = await start([running]);
    await pass(10_000);
    const before = runReads(sent);
    expect(before).toBeLessThan(12);
    await pass(10_000);
    expect(runReads(sent) - before).toBe(5);
  });

  it('shows soon that a long change has stopped', async () => {
    const reads: unknown[] = [running];
    const { panel, sent } = await start(reads);
    await pass(10_000);
    const read = runReads(sent);
    reads.push(...Array.from({ length: read - 1 }, () => running), { ...running, status: 'stopping' }, { ...done, status: 'stopped' });
    fireEvent.click(within(panel).getByRole('button', { name: 'Stop' }));
    expect(await soon(() => within(panel).queryByText('Stopping…'))).toBeInTheDocument();
    await pass(100);
    expect(within(panel).getByRole('button', { name: 'Go on' })).toBeInTheDocument();
  });

  it('keeps the focus in the panel when Apply goes, and when the change ends', async () => {
    const { panel } = await start([running, done]);
    const here = document.activeElement;
    expect(panel.contains(here)).toBe(true);
    expect(here).toHaveTextContent('Changing items: 1 of 3');
    await pass(100);
    expect(within(panel).getByText('2 items changed.')).toBeInTheDocument();
    expect(document.activeElement).toBe(here);
    expect(here).toHaveTextContent('2 items changed.');
  });

  it('goes on reading after a read that failed', async () => {
    const { panel } = await start([running, OFFLINE, done]);
    await pass(400);
    expect(within(panel).getByText('2 items changed.')).toBeInTheDocument();
  });
});
