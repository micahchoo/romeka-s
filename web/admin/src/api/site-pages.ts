/** The save of a page. Only the lazy page editor saves, so it stays out of the initial payload. */
import type { ApiClient } from './client';
import { parseSitePage } from './parse';
import type { PageId, SitePage, SitePageWrite } from './types';
import { encodeSitePage } from './write';

export const updateSitePage = async (
  api: ApiClient,
  id: PageId,
  write: SitePageWrite,
  replaces: string | null,
): Promise<SitePage> =>
  parseSitePage(
    await api.writeJson('PUT', `/api/site_pages/${String(id)}`, encodeSitePage(write), replaces),
  );
