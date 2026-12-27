/**
 * Saving a record that somebody else may have saved since this form opened.
 *
 * The form keeps the revision it opened with (its claim) and every save sends
 * it. When the server refuses, the form stays as it is and says who saved,
 * when, and how to go on: look at the saved version in another tab, or save
 * this form over it.
 */
import type { ReactElement } from 'react';
import { Suspense } from 'react';
import { savedSince } from '../api/saved-since';
import type { SavedSince } from '../api/saved-since';
import { useTranslator } from '../i18n';
import { savedSinceMessages } from '../i18n/namespaces/saved-since';
import { useSession } from './auth';
import { ErrorNotice } from './errors';
import { SaveStatus } from './fields';
import { formatDateTime } from './format';
import { useSave } from './save';
import type { SaveState } from './save';

/**
 * The revision that the next save replaces. Take it from the record when the
 * form opens, with `useRef`, and not from the record on screen at the save: the
 * page may load the record again under a form that still holds the old values.
 * Two forms over one record on one screen share it.
 */
export interface Claim {
  current: string | null;
}

export interface ClaimedSaver {
  readonly state: SaveState;
  /** `action` saves over `replaces` and answers the record as stored. */
  readonly save: (
    action: (replaces: string | null) => Promise<{ readonly revision: string | null }>,
  ) => void;
}

/** `useSave` for an existing record. */
export const useClaimedSave = (claim: Claim): ClaimedSaver => {
  const { state, save } = useSave();
  return {
    state,
    save: (action) => {
      save(async () => {
        claim.current = (await action(claim.current)).revision;
      });
    },
  };
};

const whatHappened = (
  since: SavedSince,
  you: number | null,
): 'savedSince.unknown' | 'savedSince.you' | 'savedSince.other' => {
  if (since.by === null) {
    return 'savedSince.unknown';
  }
  return since.by.id === you ? 'savedSince.you' : 'savedSince.other';
};

const Refused = ({
  since,
  message,
  claim,
  form,
  onOver,
}: Omit<ClaimedSaveStatusProps, 'state'> & {
  readonly since: SavedSince;
  readonly message: string;
}): ReactElement => {
  const { t, locale } = useTranslator(savedSinceMessages);
  const you = useSession();
  return (
    <div role="alert" className="saved-since">
      <p>
        {since.at === null
          ? message
          : t(whatHappened(since, you?.id ?? null), {
              name: since.by?.name ?? '',
              time: formatDateTime(since.at, locale),
            })}
      </p>
      <p>{t('savedSince.kept')}</p>
      <p>
        <a href={window.location.hash} target="_blank" rel="noreferrer">
          {t('savedSince.open')}
        </a>
      </p>
      <p>
        {/* It submits the form, which then sends what it holds now and not what it held when refused. */}
        <button
          type={onOver === undefined ? 'submit' : 'button'}
          form={form}
          onClick={() => {
            claim.current = since.revision;
            onOver?.();
          }}
        >
          {t('savedSince.over')}
        </button>
      </p>
    </div>
  );
};

export interface ClaimedSaveStatusProps {
  readonly state: SaveState;
  readonly claim: Claim;
  /** The id of the form, where this stands outside it. */
  readonly form?: string;
  /** Saves what the screen holds, where there is no form to submit. */
  readonly onOver?: () => void;
}

/** `SaveStatus` for a form that saves with [`useClaimedSave`]. */
export const ClaimedSaveStatus = ({ state, ...rest }: ClaimedSaveStatusProps): ReactElement => {
  const since = state.status === 'error' ? savedSince(state.error) : null;
  if (state.status !== 'error' || since === null) {
    return <SaveStatus state={state} />;
  }
  return (
    // The words of the locale may still be on their way. The form must not leave the screen for them.
    <Suspense fallback={<ErrorNotice error={state.error} />}>
      <Refused since={since} message={state.error.message} {...rest} />
    </Suspense>
  );
};

/**
 * For a screen where a click saves at once and nothing is typed: when the save
 * is refused because of an old copy, load the record again, so the next click
 * acts on what is stored.
 */
export const reloadWhenOld = async <T,>(
  save: () => Promise<T>,
  reload: () => Promise<void>,
): Promise<T> => {
  try {
    return await save();
  } catch (error: unknown) {
    if (savedSince(error) !== null) {
      await reload();
    }
    throw error;
  }
};
