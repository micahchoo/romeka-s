/**
 * One field of an item type: its name on the form, the standard term behind
 * it, what it accepts, whether it is required or private, and its help text
 * and language. Each smart default is shown and has its override in place.
 */
import { Fragment, useId, useState } from 'react';
import type { ReactElement, ReactNode } from 'react';
import { ReorderButtons, ReorderHandle } from '../../app/reorder/useReorderable';
import type { Reorderable } from '../../app/reorder/useReorderable';
import { useTermText } from '../../i18n/termComments';
import type { DataType, Property } from '../../api/types';
import { useLesson } from '../../app/lessons/lesson';
import { TermHelp, StandardTermPicker } from '../../app/standard-term-picker';
import { fieldDescription } from '../../app/plain-terms';
import { isTermListName } from '../../api/term-lists';
import { acceptChoices, acceptGroups, CORE_ACCEPTS, isCoreAccepts, isInstalled } from './accepts';
import { useItemTypesText, type ItemTypesText } from './messages';
import { patchField, textOrNull, toggleDataType, type FieldDraft, type TypeDraft } from './model';
import { plainName } from '../../app/plain-terms';

export const acceptLabel = (
  type: string,
  dataTypes: readonly DataType[],
  t: ItemTypesText,
): string => {
  if (isCoreAccepts(type)) {
    return t(CORE_ACCEPTS[type]);
  }
  const registered = dataTypes.find((dataType) => dataType.id === type);
  if (registered === undefined) {
    return t('accepts.missing', { id: type });
  }
  return isTermListName(type) ? t('accepts.termList', { list: registered.label }) : registered.label;
};

/** A choice's label inside its group, where the group's legend already says "Term lists". */
const choiceLabel = (type: string, dataTypes: readonly DataType[], t: ItemTypesText): string =>
  isTermListName(type)
    ? (dataTypes.find((dataType) => dataType.id === type)?.label ?? t('accepts.missing', { id: type }))
    : acceptLabel(type, dataTypes, t);

/** The lesson a row's standard term anchors, if any (`FieldList` picks the rows). */
export type TermLesson = 'term' | 'local-field' | null;

export interface FieldRowProps {
  readonly field: FieldDraft;
  readonly index: number;
  /** The field list's reorder model, which moves this row. */
  readonly reorder: Reorderable;
  readonly name: string;
  readonly draft: TypeDraft;
  readonly onChange: (draft: TypeDraft) => void;
  readonly onRemove: (key: string) => void;
  readonly properties: readonly Property[];
  readonly freeProperties: readonly Property[];
  readonly dataTypes: readonly DataType[];
  readonly createField: ((name: string) => Promise<Property>) | undefined;
  readonly termLesson: TermLesson;
  /** How many of the type's items fill this field, when the type is stored and the counts came. */
  readonly fill: ReactNode;
}

const AcceptsEditor = ({
  field,
  dataTypes,
  name,
  onToggle,
}: {
  readonly field: FieldDraft;
  readonly dataTypes: readonly DataType[];
  readonly name: string;
  readonly onToggle: (type: string, on: boolean) => void;
}): ReactElement => {
  const t = useItemTypesText();
  const choice = (type: string): ReactElement => (
    <label key={type}>
      <input
        type="checkbox"
        checked={field.dataTypes.includes(type)}
        onChange={(event) => {
          onToggle(type, event.target.checked);
        }}
      />
      {choiceLabel(type, dataTypes, t)}
      {isInstalled(dataTypes, type) || isCoreAccepts(type) ? null : (
        <code className="type-field-type-id">{type}</code>
      )}
    </label>
  );
  return (
    <fieldset className="type-field-accepts-list">
      <legend>{t('accepts.legend', { name })}</legend>
      {acceptGroups(acceptChoices(dataTypes, field.dataTypes)).map((entry) =>
        entry.group === 'kinds' ? (
          <Fragment key={entry.group}>{entry.types.map(choice)}</Fragment>
        ) : (
          <fieldset key={entry.group} className="type-field-accepts-group">
            <legend>{t('accepts.termLists')}</legend>
            {entry.types.map(choice)}
          </fieldset>
        ),
      )}
      <p className="field-note">{t('accepts.note')}</p>
    </fieldset>
  );
};

interface SettingsProps {
  readonly field: FieldDraft;
  readonly property: Property | undefined;
  readonly term: string;
  /** The name the form shows, for the controls' accessible names. */
  readonly name: string;
  readonly patch: (next: Partial<Omit<FieldDraft, 'key'>>) => void;
  readonly freeProperties: readonly Property[];
  readonly dataTypes: readonly DataType[];
  readonly createField: ((name: string) => Promise<Property>) | undefined;
  readonly termLesson: TermLesson;
  readonly fill: ReactNode;
}

/** The standard term behind the field, and the picker that changes it. */
const TermLine = ({
  property,
  term,
  name: shownName,
  patch,
  freeProperties,
  createField,
  termLesson,
}: SettingsProps): ReactElement => {
  const t = useItemTypesText();
  const [changing, setChanging] = useState(false);
  const lesson = useLesson(termLesson ?? 'term', termLesson !== null);
  return (
    <>
      <p className="type-field-term">
        <code>{term}</code>
        {property === undefined ? null : <TermHelp entry={property} />}
        {lesson.toggle}
        <button
          type="button"
          className="link-button"
          aria-expanded={changing}
          aria-label={t('field.changeTerm', { name: shownName })}
          onClick={() => {
            setChanging(!changing);
          }}
        >
          {t('action.change')}
        </button>
      </p>
      {lesson.panel}
      {changing ? (
        <StandardTermPicker
          label={t('field.pickTerm')}
          placeholder={t('field.pickHint')}
          entries={freeProperties}
          autoFocus
          onPick={(picked) => {
            patch({ propertyId: picked.id });
            setChanging(false);
          }}
          onCreate={
            createField === undefined
              ? undefined
              : async (name) => {
                  patch({ propertyId: (await createField(name)).id });
                  setChanging(false);
                }
          }
        />
      ) : null}
    </>
  );
};

/** What the field accepts, summed up, and the list that changes it. */
const AcceptsLine = ({ field, name: shownName, patch, dataTypes }: SettingsProps): ReactElement => {
  const t = useItemTypesText();
  const id = useId();
  const [accepting, setAccepting] = useState(false);
  return (
    <>
      <p className="type-field-accepts">
        <span>
          {t('accepts.label')}{' '}
          <strong>
            {field.dataTypes.length === 0
              ? t('accepts.any')
              : field.dataTypes.map((type) => acceptLabel(type, dataTypes, t)).join(', ')}
          </strong>
        </span>
        <button
          type="button"
          className="link-button"
          aria-expanded={accepting}
          aria-controls={`${id}-accepts`}
          aria-label={t('accepts.change', { name: shownName })}
          onClick={() => {
            setAccepting(!accepting);
          }}
        >
          {t('action.change')}
        </button>
      </p>
      <div id={`${id}-accepts`} hidden={!accepting}>
        <AcceptsEditor
          field={field}
          dataTypes={dataTypes}
          name={shownName}
          onToggle={(type, on) => {
            patch({ dataTypes: toggleDataType(field, type, on) });
          }}
        />
      </div>
    </>
  );
};

/** Required, private, and the help text and language under a fold. */
const FlagsLine = ({ field, property, name: shownName, patch }: SettingsProps): ReactElement => {
  const t = useItemTypesText();
  const text = useTermText();
  const id = useId();
  return (
    <>
      <p className="type-field-flags">
        <label>
          <input
            type="checkbox"
            aria-label={t('field.required', { name: shownName })}
            checked={field.isRequired}
            onChange={(event) => {
              patch({ isRequired: event.target.checked });
            }}
          />
          {t('field.requiredShort')}
        </label>
        <label>
          <input
            type="checkbox"
            aria-label={t('field.private', { name: shownName })}
            checked={field.isPrivate}
            onChange={(event) => {
              patch({ isPrivate: event.target.checked });
            }}
          />
          {t('field.privateShort')}
        </label>
      </p>
      <details className="type-field-more">
        <summary>{t('field.more')}</summary>
        <p>
          <label htmlFor={`${id}-help`}>{t('field.help')}</label>
          <input
            id={`${id}-help`}
            type="text"
            placeholder={(property === undefined ? null : fieldDescription(property, text)) ?? ''}
            value={field.alternateComment ?? ''}
            onChange={(event) => {
              patch({ alternateComment: textOrNull(event.target.value) });
            }}
          />
        </p>
        <p>
          <label htmlFor={`${id}-lang`}>{t('itemTypes.fieldLanguage')}</label>
          <input
            id={`${id}-lang`}
            type="text"
            className="type-field-lang"
            value={field.defaultLang ?? ''}
            onChange={(event) => {
              patch({ defaultLang: textOrNull(event.target.value) });
            }}
          />
        </p>
      </details>
    </>
  );
};

const FieldSettings = (props: SettingsProps): ReactElement => {
  const t = useItemTypesText();
  const text = useTermText();
  const { field, property, term, patch } = props;
  const [renamed, setRenamed] = useState(false);
  const lesson = useLesson('rename', renamed);
  return (
    <div className="type-field-body">
      <div className="lesson-line">
        <input
          className="type-field-name"
          type="text"
          aria-label={t('field.name', { term })}
          placeholder={property === undefined ? term : plainName(property, text)}
          value={field.alternateLabel ?? ''}
          onChange={(event) => {
            setRenamed(true);
            patch({ alternateLabel: textOrNull(event.target.value) });
          }}
        />
        {lesson.toggle}
      </div>
      {lesson.panel}
      <TermLine {...props} />
      {props.fill}
      <AcceptsLine {...props} />
      <FlagsLine {...props} />
    </div>
  );
};

interface RowActionsProps {
  readonly field: FieldDraft;
  readonly index: number;
  readonly reorder: Reorderable;
  readonly name: string;
  readonly onRemove: (key: string) => void;
}

/** Up, down and remove: the buttons beside the card. */
const RowActions = ({
  field,
  index,
  reorder,
  name: shownName,
  onRemove,
}: RowActionsProps): ReactElement => {
  const t = useItemTypesText();
  return (
    <div className="type-field-actions">
      <ReorderButtons reorder={reorder} index={index} />
      <button
        type="button"
        aria-label={t('field.remove', { name: shownName })}
        onClick={() => {
          onRemove(field.key);
        }}
      >
        <span aria-hidden="true">×</span>
      </button>
    </div>
  );
};

export const FieldRow = ({
  field,
  index,
  reorder,
  name: shownName,
  draft,
  onChange,
  onRemove,
  properties,
  freeProperties,
  dataTypes,
  createField,
  termLesson,
  fill,
}: FieldRowProps): ReactElement => {
  const property = properties.find((entry) => entry.id === field.propertyId);
  const term = property?.term ?? `#${String(field.propertyId)}`;
  const patch = (next: Partial<Omit<FieldDraft, 'key'>>): void => {
    onChange(patchField(draft, field.key, next));
  };

  return (
    <li className="type-field" {...reorder.row(index)}>
      <ReorderHandle reorder={reorder} index={index} />
      <FieldSettings
        field={field}
        property={property}
        term={term}
        name={shownName}
        patch={patch}
        freeProperties={freeProperties}
        dataTypes={dataTypes}
        createField={createField}
        termLesson={termLesson}
        fill={fill}
      />
      <RowActions
        field={field}
        index={index}
        reorder={reorder}
        name={shownName}
        onRemove={onRemove}
      />
    </li>
  );
};
