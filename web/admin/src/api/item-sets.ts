/** The saves of an item set. Only its lazy form saves, so they stay out of the initial payload. */
import type { ApiClient } from './client';
import { parseItemSet } from './parse';
import type { ItemSet, ItemSetId, ItemSetWrite } from './types';
import { encodeItemSet } from './write';

export const createItemSet = async (api: ApiClient, write: ItemSetWrite, key: string): Promise<ItemSet> =>
  parseItemSet(await api.writeJson('POST', '/api/item_sets', encodeItemSet(write, 'create'), null, key));

export const updateItemSet = async (
  api: ApiClient,
  id: ItemSetId,
  write: ItemSetWrite,
  replaces: string | null,
): Promise<ItemSet> =>
  parseItemSet(
    await api.writeJson('PUT', `/api/item_sets/${String(id)}`, encodeItemSet(write, 'update'), replaces),
  );
