/**
 * The parts of a page that load as chunks of their own, the first time each shows.
 *
 * [`lazyPart`] takes the part's props and `fallback`, which stands in as ordinary content until
 * the chunk and its message tables are in. `React.lazy` under a `Suspense` holds a fallback it has
 * shown for 300 ms, however soon the chunk arrives (PERF.md, Decision 34), and a transition holds
 * a part for the slowest other one. [`lazyInPlace`] is `React.lazy` with the same guard as below, for
 * a part that already has a `Suspense` around it.
 *
 * A chunk or a table that fails is told in the place of the part, with a way to ask again. It
 * does not go to the page's error boundary, so the page stays with everything typed into it.
 */
import { Suspense, createContext, lazy, use, useLayoutEffect, useReducer } from 'react';
import type { ComponentType, ReactElement, ReactNode } from 'react';
import { currentLocale, useTranslator } from '../i18n';
import { loadNamespaces } from '../i18n/namespace';
import { common } from '../i18n/namespaces/common';
import { useAsync } from './useAsync';

/** The failed parts on the page: one press asks for them all, as one lost file can be several parts. */
const failed = new Set<() => void>();

const PartFailed = ({ onAgain }: { readonly onAgain: () => void }): ReactElement => {
  const { t } = useTranslator(common);
  useLayoutEffect(() => {
    failed.add(onAgain);
    return () => {
      failed.delete(onAgain);
    };
  }, [onAgain]);
  return (
    <div role="alert">
      <p>{t('part.failed')}</p>
      <button
        type="button"
        onClick={() => {
          for (const again of [...failed]) {
            again();
          }
        }}
      >
        {t('part.again')}
      </button>
    </div>
  );
};

/** The chunk with its own tables, which are on their way since it ran. */
const withTables = async <T,>(load: () => Promise<T>): Promise<T> => {
  const loaded = await load();
  await loadNamespaces(currentLocale());
  return loaded;
};

export const lazyPart = <P extends object>(
  load: () => Promise<ComponentType<P>>,
): ((props: P & { readonly fallback: ReactNode }) => ReactElement) => {
  let Part: ComponentType<P> | null = null;
  const arrive = async (): Promise<void> => {
    Part = await withTables(load);
  };
  return (props) => {
    const [attempt, again] = useReducer((count: number) => count + 1, 0);
    const arrival = useAsync(() => (Part === null ? arrive() : Promise.resolve()), [attempt]);
    if (arrival.status === 'error') {
      return <PartFailed onAgain={again} />;
    }
    return <Suspense fallback={props.fallback}>{Part === null ? props.fallback : <Part {...props} />}</Suspense>;
  };
};

const Again = createContext<() => void>(() => undefined);

const FailedHere = (): ReactElement => <PartFailed onAgain={use(Again)} />;

export const lazyInPlace = <P extends object>(
  load: () => Promise<ComponentType<P>>,
): ((props: P) => ReactElement) => {
  // React keeps a failed `lazy` failed, so this one never fails and asking again makes another.
  const attempt = (): ComponentType<P> =>
    lazy(() =>
      withTables(load)
        .catch((error: unknown): ComponentType<P> => {
          console.error(error);
          return FailedHere;
        })
        .then((part) => ({ default: part })),
    );
  let Part = attempt();
  return (props) => {
    const [, show] = useReducer((count: number) => count + 1, 0);
    const again = (): void => {
      Part = attempt();
      show();
    };
    return (
      <Again value={again}>
        <Part {...props} />
      </Again>
    );
  };
};
