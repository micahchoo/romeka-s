/**
 * One change of the site's saved page templates. They are one list in the site's
 * settings, so a change writes the whole list.
 */
import { api } from '../../api/client';
import { savedSince } from '../../api/saved-since';
import type { JsonValue, Site, SiteId } from '../../api/types';
import { encodeSiteSettings } from '../../api/write';
import type { Claim } from '../../app/saved-since';
import { SAVED_TEMPLATES_KEY, savedTemplates, savedTemplatesWire } from './templates';
import type { SavedTemplate } from './templates';

/**
 * Apply `change` to the list in `settings` and store it. When the site was saved
 * since `claim`, apply it to the list that is stored now: adding, renaming or
 * deleting one template means the same there, so nobody is asked.
 *
 * `claim` then stays as it was. The other forms on the screen still show the
 * older site, and their save must be refused. Answers the settings as stored.
 */
export const changeTemplates = async (
  siteId: SiteId,
  settings: JsonValue | null,
  claim: Claim,
  change: (templates: readonly SavedTemplate[]) => readonly SavedTemplate[],
): Promise<JsonValue | null> => {
  const write = (from: JsonValue | null, replaces: string | null): Promise<Site> =>
    api.patchSite(
      siteId,
      encodeSiteSettings({ [SAVED_TEMPLATES_KEY]: savedTemplatesWire(change(savedTemplates(from))) }),
      replaces,
    );
  try {
    const site = await write(settings, claim.current);
    claim.current = site.revision;
    return site.siteSettings;
  } catch (error: unknown) {
    if (savedSince(error) === null) {
      throw error;
    }
    const now = await api.getSite(siteId);
    return (await write(now.siteSettings, now.revision)).siteSettings;
  }
};
