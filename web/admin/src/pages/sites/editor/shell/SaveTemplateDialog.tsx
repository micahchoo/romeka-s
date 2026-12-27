/**
 * The save-as-template dialog: a name, a description and the button that writes
 * the site's `romeka_page_templates` row. The shell loads it on demand, so it is
 * its own chunk and the editor does not carry it until the user opens it.
 */
import type { ReactElement } from 'react';
import { useState } from 'react';
import type { JsonValue, SiteId } from '../../../../api/types';
import { SaveStatus, TextField } from '../../../../app/fields';
import type { Claim } from '../../../../app/saved-since';
import { useSave } from '../../../../app/save';
import { useTranslator } from '../../../../i18n';
import { changeTemplates } from '../../changeTemplates';
import { newTemplateId } from '../../templates';
import { toSavedTemplate } from '../wire';
import type { PageContent } from '../draft';
import { common } from '../../../../i18n/namespaces/common';
import { sites } from '../../../../i18n/namespaces/sites';
import { editor } from '../../../../i18n/namespaces/editor';

export interface SaveTemplateDialogProps {
  readonly siteId: SiteId;
  /** The site settings the editor loaded, so the write appends to what exists. */
  readonly siteSettings: JsonValue | null;
  readonly claim: Claim;
  readonly draft: PageContent;
  /** The site settings map after the write, so the editor's lists update. */
  readonly onSaved: (settings: JsonValue | null) => void;
  readonly onClose: () => void;
}

export const SaveTemplateDialog = ({
  siteId,
  siteSettings,
  claim,
  draft,
  onSaved,
  onClose,
}: SaveTemplateDialogProps): ReactElement => {
  const { t } = useTranslator(common, sites, editor);
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const { state: saveState, save } = useSave();
  const trimmed = name.trim();

  const submit = (event: { preventDefault: () => void }): void => {
    event.preventDefault();
    if (trimmed === '') {
      return;
    }
    save(async () => {
      const template = toSavedTemplate(draft, newTemplateId(), trimmed, description.trim());
      onSaved(
        await changeTemplates(siteId, siteSettings, claim, (stored) => [...stored, template]),
      );
    });
  };

  return (
    <div className="template-dialog-backdrop">
      <div
        className="template-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={t('template.saveAs')}
      >
        <h2>{t('template.saveAs')}</h2>
        <form onSubmit={submit}>
          <TextField id="template-name" label={t('template.name')} value={name} onChange={setName} />
          <TextField
            id="template-description"
            label={t('template.description')}
            value={description}
            onChange={setDescription}
          />
          <SaveStatus state={saveState} />
          <div className="template-dialog-actions">
            <button type="submit" disabled={trimmed === '' || saveState.status === 'saving'}>
              {t('template.saveAs')}
            </button>
            <button type="button" onClick={onClose}>
              {t('action.cancel')}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
