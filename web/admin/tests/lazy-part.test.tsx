/**
 * A part whose chunk, or whose message table, does not arrive: the page around it stays with what
 * was typed into it, and the part comes when it is asked for again.
 */
import { fireEvent, render, screen } from '@testing-library/react';
import { Suspense } from 'react';
import type { ReactElement } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { lazyInPlace, lazyPart } from '../src/app/lazy-part';
import { setLocale, useTranslator } from '../src/i18n';
import { defineNamespace } from '../src/i18n/namespace';

const Colours = ({ name }: { readonly name: string }): ReactElement => <p>Colours of {name}</p>;

type Load = () => Promise<typeof Colours>;

const kinds: readonly (readonly [string, (load: Load) => ReactElement])[] = [
  [
    'lazyPart',
    (load) => {
      const Part = lazyPart(load);
      return <Part name="the page" fallback={<p>Loading</p>} />;
    },
  ],
  [
    'lazyInPlace',
    (load) => {
      const Part = lazyInPlace(load);
      return (
        <Suspense fallback={<p>Loading</p>}>
          <Part name="the page" />
        </Suspense>
      );
    },
  ],
];

const openForm = (part: ReactElement): HTMLElement => {
  render(
    <form>
      <input aria-label="Title" />
      {part}
    </form>,
  );
  const title = screen.getByLabelText('Title');
  fireEvent.change(title, { target: { value: 'Typed, not saved' } });
  return title;
};

afterEach(async () => {
  await setLocale('en');
});

describe.each(kinds)('%s', (_, show) => {
  it('keeps the form when its chunk fails, and shows the part when asked again', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const load = vi
      .fn<Load>()
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockResolvedValue(Colours);
    const title = openForm(show(load));

    expect(await screen.findByRole('alert')).toHaveTextContent('This part did not load.');
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
    await vi.waitFor(() => {
      expect(load).toHaveBeenCalledTimes(2);
    });
    fireEvent.click(await screen.findByRole('button', { name: 'Try again' }));

    expect(await screen.findByText('Colours of the page')).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(title).toBeInTheDocument();
    expect(title).toHaveValue('Typed, not saved');
  });

  it('asks for every failed part with one press', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const load = vi
      .fn<Load>()
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockResolvedValue(Colours);
    openForm(
      <>
        {show(load)}
        {show(load)}
      </>,
    );
    await vi.waitFor(() => {
      expect(screen.getAllByRole('alert')).toHaveLength(2);
    });

    fireEvent.click(screen.getAllByRole('button', { name: 'Try again' })[0] ?? document.body);

    expect(await screen.findAllByText('Colours of the page')).toHaveLength(2);
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('asks again for a press in the moment its button appears', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const load = vi
      .fn<Load>()
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockResolvedValue(Colours);
    // An observer is told right after the commit, before React runs its passive effects.
    const press = new MutationObserver(() => {
      const button = screen.queryByRole('button', { name: 'Try again' });
      if (button !== null) {
        press.disconnect();
        button.click();
      }
    });
    press.observe(document.body, { childList: true, subtree: true });
    openForm(show(load));

    expect(await screen.findByText('Colours of the page')).toBeVisible();
    expect(load).toHaveBeenCalledTimes(2);
  });

  it('keeps the form when the message table of the chunk fails', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await setLocale('es');
    const table = vi
      .fn<() => Promise<{ readonly 'colours.of': string }>>()
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockRejectedValueOnce(new TypeError('Failed to fetch dynamically imported module'))
      .mockResolvedValue({ 'colours.of': 'Colores' });
    const load = async (): Promise<typeof Colours> => {
      const words = defineNamespace('colours-test', { 'colours.of': 'Colours' }, {
        es: table, hi: table, mr: table, ml: table, ta: table, kn: table, te: table, ne: table,
      });
      const Named = ({ name }: { readonly name: string }): ReactElement => {
        const { t } = useTranslator(words);
        return <p>{`${t('colours.of')}: ${name}`}</p>;
      };
      return Promise.resolve(Named);
    };
    const title = openForm(show(load));

    fireEvent.click(await screen.findByRole('button', { name: 'Intentarlo de nuevo' }));

    expect(await screen.findByText('Colores: the page')).toBeVisible();
    expect(title).toHaveValue('Typed, not saved');
  });
});
