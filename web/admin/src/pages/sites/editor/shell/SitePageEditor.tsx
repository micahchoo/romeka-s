/**
 * The page editor route: it loads the site, the stored page (or nothing for a
 * create) and the option lists the block fields share, then hands them to one
 * editor. The route module is lazy, so nothing here loads until a page opens.
 */
import { useEffect } from 'react';
import type { ReactElement } from 'react';
import { api } from '../../../../api/client';
import type { PageId, Site, SiteId } from '../../../../api/types';
import { ErrorNotice } from '../../../../app/errors';
import { useAsync } from '../../../../app/useAsync';
import { useTranslator } from '../../../../i18n';
import { usePageOpen } from '../../SiteFrame';
import { useEditorText } from '../messages';
import { listsAttachedOnly } from '../fields/listReach';
import { loadEditorOptions } from '../options';
import type { EditorOptions } from '../options';
import { PageEditor } from './PageEditor';

interface Surroundings {
  readonly site: Site;
  readonly options: EditorOptions;
}

const loadSurroundings = async (siteId: SiteId): Promise<Surroundings> => {
  // The option lists need only the site id, so they load beside the site. They are
  // awaited after it, so a missing site shows its own error, not a list's.
  const optionLists = loadEditorOptions(siteId);
  optionLists.catch(() => undefined);
  const site = await api.getSite(siteId);
  const options = await optionLists;
  return {
    site,
    options: { ...options, themeSettings: site.themeSettings, attachedOnly: listsAttachedOnly(site.siteSettings) },
  };
};

export const SitePageEditor = ({
  siteId,
  pageId,
}: {
  readonly siteId: SiteId;
  readonly pageId: PageId | null;
}): ReactElement => {
  const { t } = useTranslator();
  const page = useAsync(async () => (pageId === null ? null : api.getSitePage(pageId)), [pageId]);
  const around = useAsync(() => loadSurroundings(siteId), [siteId]);
  const pageOpen = usePageOpen();
  // The frame gets the title as soon as the page is here, not after the lists, and
  // loses it with the editor: the page may have another title when it opens again.
  useEffect(() => {
    if (page.status !== 'ready') {
      return undefined;
    }
    pageOpen(page.data);
    return () => {
      pageOpen(null);
    };
  }, [page, pageOpen]);
  // The editor's own table suspends the route until it arrives, so no label renders in English.
  useEditorText();

  if (page.status === 'error') {
    return <ErrorNotice error={page.error} />;
  }
  if (page.status === 'loading' || around.status === 'loading') {
    return <p role="status">{t('loading.page')}</p>;
  }
  if (around.status === 'error') {
    return <ErrorNotice error={around.error} />;
  }
  return (
    <PageEditor
      key={pageId === null ? 'new' : String(pageId)}
      siteId={siteId}
      pageId={pageId}
      site={around.data.site}
      page={page.data}
      options={around.data.options}
    />
  );
};
