/**
 * The 409 for a save of an old copy: the record was saved after the caller read
 * it. A read answers a revision, a save sends it back as what it replaces, and
 * the refusal names the revision that is stored now.
 *
 * Only a lazy route saves, so this module stays out of the initial payload.
 */
import { ApiError } from './client';
import { REVISION, asDateTime, isRecord, nullableField, parsePageAuthor } from './parse';
import type { PageAuthor } from './types';

export interface SavedSince {
  /** When the stored state was saved, `null` when the server does not know. */
  readonly at: string | null;
  /** Who saved it; `null` for a bulk change, an import or another program. */
  readonly by: PageAuthor | null;
  /** The stored revision: a save that sends it replaces that state. */
  readonly revision: string;
}

/** What the refusal says, or `null` for any other error. */
export const savedSince = (error: unknown): SavedSince | null => {
  if (!(error instanceof ApiError) || error.status !== 409 || !isRecord(error.body)) {
    return null;
  }
  const errors = error.body['errors'];
  const revision = isRecord(errors) ? errors[REVISION] : null;
  if (!isRecord(errors) || typeof revision !== 'string') {
    return null;
  }
  const path = ['errors'];
  return {
    at: nullableField(errors, 'o:modified', path, asDateTime),
    by: nullableField(errors, 'o:user', path, parsePageAuthor),
    revision,
  };
};
