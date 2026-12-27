/**
 * What a form says when its record was saved by somebody else in the meantime
 * (`src/app/saved-since.tsx`). Fetched when a form first says it.
 */
import { defineNamespace } from '../../namespace';
import type { Table } from '../../namespace';

export const en = {
  'savedSince.other': '{name} saved this on {time}, after you opened it.',
  'savedSince.you': 'You saved this in another window on {time}, after you opened it here.',
  'savedSince.unknown': 'This was changed on {time}, after you opened it.',
  'savedSince.kept': 'Your changes are not saved yet. They are still in this form.',
  'savedSince.open': 'See the saved version in a new tab',
  'savedSince.over': 'Save mine over it',
} as const;

/** A complete table of this namespace, in one locale. */
export type SavedSinceMessages = Table<keyof typeof en>;

export const savedSinceMessages = defineNamespace(
  'saved-since',
  en,
  {
    es: () => import('./locales/es').then((module) => module.es),
    hi: () => import('./locales/hi').then((module) => module.hi),
    mr: () => import('./locales/mr').then((module) => module.mr),
    ml: () => import('./locales/ml').then((module) => module.ml),
    ta: () => import('./locales/ta').then((module) => module.ta),
    kn: () => import('./locales/kn').then((module) => module.kn),
    te: () => import('./locales/te').then((module) => module.te),
    ne: () => import('./locales/ne').then((module) => module.ne),
  },
  { onFirstRead: true },
);
