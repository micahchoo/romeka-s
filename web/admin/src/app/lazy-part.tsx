/**
 * A part of a page in a chunk of its own, loaded when it first shows. It takes the part's props
 * and `fallback`, which stands in as ordinary content until the chunk and its message tables are
 * in. `React.lazy` under a `Suspense` holds a fallback it has shown for 300 ms, however soon the
 * chunk arrives (PERF.md, Decision 34), and a transition holds a part for the slowest other one.
 *
 * A chunk that fails goes to the page's error boundary, and the next opening asks for it again.
 */
import { Suspense } from 'react';
import type { ComponentType, ReactElement, ReactNode } from 'react';
import { currentLocale } from '../i18n';
import { loadNamespaces } from '../i18n/namespace';
import { useAsync } from './useAsync';

export const lazyPart = <P extends object>(
  load: () => Promise<ComponentType<P>>,
): ((props: P & { readonly fallback: ReactNode }) => ReactElement) => {
  let Part: ComponentType<P> | null = null;
  const arrive = async (): Promise<void> => {
    const loaded = await load();
    // The chunk's own tables are on their way since it ran; a part that rendered before them
    // would suspend. A table that fails is asked for again, and reported, by the part's read.
    await loadNamespaces(currentLocale()).catch(() => undefined);
    Part = loaded;
  };
  return (props) => {
    const arrival = useAsync(() => (Part === null ? arrive() : Promise.resolve()), []);
    if (arrival.status === 'error') {
      throw arrival.error;
    }
    return <Suspense fallback={props.fallback}>{Part === null ? props.fallback : <Part {...props} />}</Suspense>;
  };
};
