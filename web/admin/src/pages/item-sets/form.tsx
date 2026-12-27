import type { ReactElement, SyntheticEvent } from 'react';
import { useState, useRef } from 'react';
import { api } from '../../api/client';
import { createItemSet, updateItemSet } from '../../api/item-sets';
import type { ItemSet, ItemSetId, ItemSetWrite } from '../../api/types';
import { toValueWrites, type ResourceDraft } from '../../app/draft';
import { CheckboxField, ResourceFields, SubmitRow } from '../../app/fields';
import { ErrorNotice, FormErrors } from '../../app/errors';
import { installation } from '../../app/installation';
import { loadFormOptions, type FormOptions } from '../../app/options';
import { ClaimedSaveStatus, useClaimedSave } from '../../app/saved-since';
import { useAsync } from '../../app/useAsync';
import { draftErrors, openDraft, templateById } from '../../app/value-fields';
import { CreatedOnce } from '../../api/created-once';
import { useMay } from '../../app/may';
import { createLocalField } from '../../app/local-fields';
import { ValuesEditor } from '../../app/values-editor';
import { useTranslator } from '../../i18n';
import { useTermText } from '../../i18n/termComments';
import { common } from '../../i18n/namespaces/common';
import { resources } from '../../i18n/namespaces/resources';
import { SetDeleteReadingCounts } from './delete';
import { setPlaceHref } from './facts';

interface Loaded {
  readonly itemSet: ItemSet | null;
  readonly options: FormOptions;
}

const load = async (itemSetId: ItemSetId | null): Promise<Loaded> => {
  const [itemSet, options] = await Promise.all([
    itemSetId === null ? Promise.resolve(null) : api.getItemSet(itemSetId),
    loadFormOptions(),
  ]);
  return { itemSet, options };
};

const ItemSetEditor = ({
  itemSetId,
  loaded,
}: {
  readonly itemSetId: ItemSetId | null;
  readonly loaded: Loaded;
}): ReactElement => {
  const { t } = useTranslator(common, resources);
  const text = useTermText();
  const { options } = loaded;
  const [draft, setDraft] = useState<ResourceDraft>(() => {
    const opened = openDraft(loaded.itemSet, options.templates, options.properties);
    // `item-set/form.phtml`: a new item set starts private when
    // `default_to_private_item_sets` is on.
    return loaded.itemSet === null && installation().defaultPrivateItemSets
      ? { ...opened, isPublic: false }
      : opened;
  });
  const [isOpen, setIsOpen] = useState(loaded.itemSet?.isOpen ?? false);
  const [formErrors, setFormErrors] = useState<readonly string[]>([]);
  const claim = useRef(loaded.itemSet?.revision ?? null);
  const [creates] = useState(() => new CreatedOnce<'ItemSetId'>());
  const { state: saveState, save } = useClaimedSave(claim);
  const may = useMay();
  const stored = loaded.itemSet;

  const submit = (event: SyntheticEvent<HTMLFormElement>): void => {
    event.preventDefault();
    const errors = draftErrors(draft, options.templates, options.properties, t, text);
    setFormErrors(errors);
    if (errors.length > 0) {
      return;
    }
    const write: ItemSetWrite = {
      isPublic: draft.isPublic,
      owner: draft.owner,
      resourceClass: draft.resourceClass,
      resourceTemplate: draft.resourceTemplate,
      thumbnail: draft.thumbnail,
      isOpen,
      values: toValueWrites(draft.values),
    };
    save(async (replaces) => {
      if (itemSetId === null) {
        const created = await creates.save(
          {
            create: (key) => createItemSet(api, write, key),
            update: (id, over) => updateItemSet(api, id, write, over),
          },
          replaces,
        );
        window.location.hash = setPlaceHref(created.id);
        return created;
      }
      return updateItemSet(api, itemSetId, write, replaces);
    });
  };

  return (
    <div>
      <form onSubmit={submit}>
        <ResourceFields
          idPrefix="item-set"
          kind="item-sets"
          draft={draft}
          onChange={setDraft}
          options={options}
          editing={stored !== null}
        />
        <CheckboxField
          id="item-set-open"
          label={t('itemSets.open')}
          checked={isOpen}
          onChange={setIsOpen}
        />
        <ValuesEditor
          idPrefix="item-set"
          draft={draft}
          onChange={setDraft}
          template={templateById(options.templates, draft.resourceTemplate)}
          properties={options.properties}
          dataTypes={options.dataTypes}
          createField={may('create', 'properties') ? createLocalField : undefined}
        />
        <FormErrors errors={formErrors} />
        <ClaimedSaveStatus state={saveState} claim={claim} />
        <SubmitRow
          label={itemSetId === null ? t('itemSets.add') : t('action.save')}
          busy={saveState.status === 'saving'}
        />
      </form>
      {stored === null ? null : <SetDeleteReadingCounts set={stored} />}
    </div>
  );
};

/** `Admin/ItemSetController::addAction` and `::editAction`. */
export const ItemSetForm = ({
  itemSetId,
}: {
  readonly itemSetId: ItemSetId | null;
}): ReactElement => {
  const { t } = useTranslator(common, resources);
  const state = useAsync(() => load(itemSetId), [itemSetId]);

  if (state.status === 'loading') {
    return <p role="status">{t('loading.itemSet')}</p>;
  }
  if (state.status === 'error') {
    return <ErrorNotice error={state.error} />;
  }
  return (
    <ItemSetEditor
      key={itemSetId === null ? 'new' : String(itemSetId)}
      itemSetId={itemSetId}
      loaded={state.data}
    />
  );
};
