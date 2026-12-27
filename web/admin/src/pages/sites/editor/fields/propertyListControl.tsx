/**
 * The control of the `propertyList` kind: an ordered list of property terms,
 * such as the fields an item-with-metadata block shows. Only that block uses
 * it, so its field loads as its own chunk (PERF.md, Decision 25).
 */
import type { ReactElement } from 'react';
import { Suspense } from 'react';
import { lazyInPlace } from '../../../../app/lazy-part';
import { ControlLoading } from './ControlLoading';
import { useEditorText } from '../messages';
import { asList } from './controlBase';
import type { ControlProps, FieldOf } from './controlBase';

const PropertyListField = lazyInPlace(() =>
  import('./PropertyListField').then((module) => module.PropertyListField),
);

export const PropertyListControl = ({
  field,
  id,
  value,
  onChange,
}: ControlProps & { readonly field: FieldOf<'propertyList'> }): ReactElement => {
  const e = useEditorText();
  return (
    <Suspense fallback={<ControlLoading />}>
      <PropertyListField
        id={id}
        label={e(field.label)}
        help={e(field.help)}
        value={asList(value)}
        onChange={onChange}
      />
    </Suspense>
  );
};
