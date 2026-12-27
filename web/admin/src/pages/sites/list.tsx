import type { ReactElement } from 'react';
import { api } from '../../api/client';
import { installation } from '../../app/installation';
import { formatDateTime } from '../../app/format';
import { ListPage } from '../../app/list';
import { useMay } from '../../app/may';
import { useTranslator } from '../../i18n';
import { themeLabel } from './SiteFrame';
import { common } from '../../i18n/namespaces/common';
import { sites } from '../../i18n/namespaces/sites';

/** `SiteAdmin/IndexController::indexAction`: the site browse table. */
export const SiteList = (): ReactElement => {
  const { t, locale } = useTranslator(common, sites);
  const may = useMay();
  const resource = t('resource.sites');
  return (
    <div>
      {may('create', 'sites') ? (
        <p>
          <a href="#/sites/new">{t('sites.add')}</a>
        </p>
      ) : null}
      <ListPage
        resourceLabel={resource}
        emptyMessage={t('list.empty', { resource })}
        load={(page) => api.listSites({ page, perPage: installation().perPage, sortBy: 'id', sortOrder: 'asc' })}
        rowKey={(site) => String(site.id)}
        columns={[
          {
            header: t('column.title'),
            cell: (site) => <a href={`#/sites/${String(site.id)}`}>{site.title}</a>,
          },
          { header: t('column.slug'), cell: (site) => site.slug },
          { header: t('column.theme'), cell: (site) => themeLabel(site.theme, t) },
          { header: t('column.public'), cell: (site) => (site.isPublic ? t('common.yes') : t('common.no')) },
          { header: t('column.created'), cell: (site) => formatDateTime(site.created, locale) },
        ]}
      />
    </div>
  );
};
