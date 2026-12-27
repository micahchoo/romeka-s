/**
 * "Create a new field": a property in this archive's own vocabulary, made the
 * first time someone needs a field no standard names.
 *
 * The vocabulary is an ordinary upstream vocabulary, prefix `local`, so its
 * terms resolve to this archive and another Omeka S reads them like any other.
 */
import { api } from '../api/client';
import { parseProperty } from '../api/parse';
import type { Property } from '../api/types';

/** A term of this archive's own vocabulary, such as `local:shelfMark`. */
export const isLocalTerm = (term: string): boolean => term.startsWith('local:');

/**
 * The property for a field named in plain words, made with its vocabulary on
 * first use. The server finds a field by its label or gives the new one a free
 * local name (`omeka_api::local_fields`).
 */
export const createLocalField = async (name: string): Promise<Property> =>
  parseProperty(await api.writeJson('POST', '/api/romeka/fields', { 'o:label': name.trim() }));
