/**
 * A create that makes one record, however often it is sent. The answer to a
 * create can be lost while the record is stored; the person sees an error and
 * saves again. Each form keeps one key for its record, the server knows it, and
 * a save with newer text goes into the record that is there.
 *
 * Only a lazy route creates, so this module stays out of the initial payload.
 */
import { ApiError } from './client';
import { REVISION, brandId, isRecord } from './parse';
import type { Id } from './types';

/** A new key. `randomUUID` is missing on a plain `http://` address, `getRandomValues` is not. */
const newKey = (): string =>
  Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, '0')).join('');

/** The record that the key made from an earlier text, as the 409 names it. */
const createdBefore = (error: unknown): { readonly id: number; readonly revision: string } | null => {
  if (!(error instanceof ApiError) || error.status !== 409 || !isRecord(error.body)) {
    return null;
  }
  const errors = error.body['errors'];
  if (!isRecord(errors)) {
    return null;
  }
  const id = errors['o:id'];
  const revision = errors[REVISION];
  return typeof id === 'number' && typeof revision === 'string' ? { id, revision } : null;
};

export interface Creates<Name extends string, T> {
  readonly create: (key: string) => Promise<T>;
  /** Writes the text over record `id`, which an earlier send of this create made. */
  readonly update: (id: Id<Name>, replaces: string) => Promise<T>;
}

/** The creates of one form or one row, which make one record together. */
export class CreatedOnce<Name extends string> {
  private key = newKey();

  /**
   * `replaces` is what the person chose to save over, `null` before they were
   * asked: then the record is changed only if nobody else saved it.
   */
  async save<T>({ create, update }: Creates<Name, T>, replaces: string | null = null): Promise<T> {
    try {
      return await create(this.key);
    } catch (error: unknown) {
      const before = createdBefore(error);
      if (before !== null) {
        return update(brandId<Name>(before.id), replaces ?? before.revision);
      }
      if (error instanceof ApiError && error.status === 404) {
        // The record was made and is deleted since. The next save makes a new one.
        this.key = newKey();
      }
      throw error;
    }
  }
}
