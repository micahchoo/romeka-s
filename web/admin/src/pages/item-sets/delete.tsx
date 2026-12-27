/**
 * The item set delete, on the set's card and on its edit form. The set moves to the trash, so
 * the confirmation states what it changes and what Undo puts back: the items stay and leave the
 * set, and the sites that show the set and the term lists that read it lose it, until Undo.
 */
import type { ReactElement } from 'react';
import type { ItemSet, ItemSetId } from '../../api/types';
import { useAsync } from '../../app/useAsync';
import type { AsyncState } from '../../app/useAsync';
import { useMay } from '../../app/may';
import { useTranslator } from '../../i18n';
import { common } from '../../i18n/namespaces/common';
import { resources } from '../../i18n/namespaces/resources';
import { TrashOpener } from '../trash/opener';
import { loadSetCounts, loadSetTermLists } from './facts';
import type { SetCounts } from './facts';

const Consequences = ({ counts }: { readonly counts: AsyncState<SetCounts> }): ReactElement | null => {
  const { t, number } = useTranslator(common, resources);
  if (counts.status === 'loading') {
    return <p role="status">{t('setDelete.counting')}</p>;
  }
  // A failed count leaves the confirmation as it was before the counts existed.
  if (counts.status === 'error') {
    return null;
  }
  const { itemCount, sites } = counts.data;
  return (
    <>
      <p>
        {itemCount === 0
          ? t('setDelete.itemsNone')
          : itemCount === 1
            ? t('setDelete.itemsOne')
            : t('setDelete.itemsMany', { count: number(itemCount) })}
      </p>
      {sites.length === 0 ? null : (
        <p>
          {sites.length === 1
            ? t('setDelete.sitesOne')
            : t('setDelete.sitesMany', { count: number(sites.length) })}
        </p>
      )}
    </>
  );
};

/** Read when the confirmation opens. Nothing shows for a set no term list reads, or a failed read. */
const TermListsLosingIt = ({ id }: { readonly id: ItemSetId }): ReactElement | null => {
  const { t } = useTranslator(common, resources);
  const lists = useAsync(() => loadSetTermLists(id), [id]);
  return lists.status === 'ready' && lists.data.length > 0 ? (
    <p>{t('setDelete.termLists', { lists: lists.data.join(', ') })}</p>
  ) : null;
};

export const SetDeleteControl = ({
  set,
  counts,
}: {
  readonly set: ItemSet;
  readonly counts: AsyncState<SetCounts>;
}): ReactElement | null => {
  const { t } = useTranslator(common, resources);
  const may = useMay();
  if (!may('delete', 'item_sets', set.owner?.id)) {
    return null;
  }
  return (
    <TrashOpener
      label={t('itemSets.deleteLabel')}
      target={{ of: 'item_sets', id: set.id }}
      name={set.title ?? t('itemSets.rowName', { id: set.id })}
      detail={
        <>
          <Consequences counts={counts} />
          <TermListsLosingIt id={set.id} />
        </>
      }
    />
  );
};

/** The edit form's delete: it reads the counts itself, so a failed count never blocks the form. */
export const SetDeleteReadingCounts = ({ set }: { readonly set: ItemSet }): ReactElement => {
  const counts = useAsync(() => loadSetCounts(set.id), [set.id]);
  return <SetDeleteControl set={set} counts={counts} />;
};
