/**
 * Shows `loading` for a view `id` has just named, and the view in a deferred
 * render. React holds a Suspense boundary that has shown its fallback for
 * 300 ms before it shows the content, so a chunk that arrives in 10 ms would
 * still cost a third of a second. Here `loading` is content, and the shell's
 * boundary never falls back: the deferred render commits as soon as the view
 * stops suspending on its chunk or its message table.
 *
 * It needs a Suspense boundary above it that is already on screen, and none
 * between it and the view.
 */
import { useDeferredValue } from 'react';
import type { ReactElement, ReactNode } from 'react';

export const DeferredView = ({
  id,
  loading,
  children,
}: {
  readonly id: string;
  readonly loading: ReactElement;
  readonly children: ReactNode;
}): ReactNode => (useDeferredValue<string | null>(id, null) === id ? children : loading);
