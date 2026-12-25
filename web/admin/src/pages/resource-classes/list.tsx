import type { ReactElement } from 'react';
import { api } from '../../api/client';
import { placesApi } from '../../api/places';
import { listVocabularies } from '../../api/vocabularies';
import type { ApiPage, ResourceClass } from '../../api/types';
import { vocabularyLabels } from '../../app/labels';
import type { TermName } from '../../app/labels';
import { ListPage, mapPage } from '../../app/list';
import { useAsync } from '../../app/useAsync';
import { useTranslator } from '../../i18n';
import { useTermText } from '../../i18n/termComments';
import { DefinedTerm } from '../standards/definition';
import { standardsHref } from '../standards/routes';
import { loadTemplateUsage } from '../standards/usage';
import { common } from '../../i18n/namespaces/common';
import { standards } from '../../i18n/namespaces/standards';

const PER_PAGE = 100;

interface ClassRow {
  readonly resourceClass: ResourceClass;
  readonly vocabulary: TermName | null;
  readonly templates: number;
}

const load = async (page: number): Promise<ApiPage<ClassRow>> => {
  const [classes, vocabularies, usage] = await Promise.all([
    api.listResourceClasses({ page, perPage: PER_PAGE, sortBy: 'id', sortOrder: 'asc' }),
    listVocabularies(api, { perPage: 100 }),
    loadTemplateUsage(),
  ]);
  const labels = vocabularyLabels(vocabularies.items);
  return mapPage(classes, (resourceClass) => ({
    resourceClass,
    vocabulary: labels.get(resourceClass.vocabulary.id) ?? null,
    templates: usage.classes.get(resourceClass.id) ?? 0,
  }));
};

/**
 * `Admin/ResourceClassController`: every class of every vocabulary in one
 * table, with the item types and the items that use it.
 */
export const ResourceClassList = (): ReactElement => {
  const { t, number } = useTranslator(common, standards);
  const text = useTermText();
  const resource = t('resource.resourceClasses');
  // One read counts every class, for all pages. It stays out of `load`, so the table does not wait
  // for it and still draws, with blank counts, when it fails.
  const counts = useAsync(async () => {
    const used = await placesApi.classCounts();
    return new Map(used.map((entry) => [entry.id, entry.count]));
  }, []);
  return (
    <div>
      <p>
        <a href={standardsHref('classes', 'new')}>{t('resourceClasses.add')}</a>
      </p>
      <ListPage<ClassRow>
        resourceLabel={resource}
        emptyMessage={t('list.empty', { resource })}
        load={load}
        rowKey={(row) => String(row.resourceClass.id)}
        columns={[
          {
            header: t('column.term'),
            cell: ({ resourceClass }) => (
              <DefinedTerm term={resourceClass.term} comment={text.comment(resourceClass.term, resourceClass.comment)}>
                <a href={standardsHref('classes', resourceClass.id)}>{resourceClass.term}</a>
              </DefinedTerm>
            ),
          },
          {
            header: t('column.label'),
            cell: (row) => text.label(row.resourceClass.term, row.resourceClass.label) ?? '',
          },
          {
            header: t('column.vocabulary'),
            cell: ({ vocabulary }) => (vocabulary === null ? '' : text.label(vocabulary.term, vocabulary.label)),
          },
          { header: t('page.itemTypes'), cell: (row) => number(row.templates), numeric: true },
          {
            header: t('page.items'),
            // The answer names only the classes in use, so a class it lacks has no items.
            cell: (row) =>
              counts.status === 'ready' ? number(counts.data.get(row.resourceClass.id) ?? 0) : null,
            numeric: true,
          },
        ]}
      />
    </div>
  );
};
