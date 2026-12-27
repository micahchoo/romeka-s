/**
 * The editor's save: create a new page, or save an edited one over the
 * revision its draft is based on. A save the server refuses because the
 * page was saved since becomes a conflict, which the user resolves by loading
 * their version (mine stays in undo) or by saving mine over it.
 */
import { useEffect, useState } from 'react';
import { api } from '../../../../api/client';
import { savedSince } from '../../../../api/saved-since';
import type { SavedSince } from '../../../../api/saved-since';
import { updateSitePage } from '../../../../api/site-pages';
import type { SiteId, SitePage } from '../../../../api/types';
import { useSave } from '../../../../app/save';
import type { SaveState } from '../../../../app/save';
import { usePageOpen } from '../../SiteFrame';
import type { DraftAction, PageContent } from '../draft';
import { toPageWrite } from '../wire';

export interface PageSaveOptions {
  readonly page: SitePage | null;
  readonly siteId: SiteId;
  readonly draft: PageContent;
  readonly valid: boolean;
  readonly dispatch: (action: DraftAction) => void;
  /** After a create, before the route moves to the new page. */
  readonly onCreated: (page: SitePage) => void;
  /** The status line's message for a refused save. */
  readonly notSaved: string;
}

export interface PageSave {
  readonly state: SaveState;
  /** The page as last read or saved, a new object each time: what the draft is based on. */
  readonly stored: SitePage | null;
  /** A save the server refused: who saved the stored page, and when. */
  readonly conflict: SavedSince | null;
  /** True while their version loads. */
  readonly resolving: boolean;
  readonly save: () => void;
  readonly showTheirs: () => void;
  readonly keepMine: () => void;
  readonly dismiss: () => void;
}

export const usePageSave = ({
  page,
  siteId,
  draft,
  valid,
  dispatch,
  onCreated,
  notSaved,
}: PageSaveOptions): PageSave => {
  const { state, save } = useSave();
  const [stored, setStored] = useState(page);
  const [conflict, setConflict] = useState<SavedSince | null>(null);
  const [resolving, setResolving] = useState(false);
  const pageOpen = usePageOpen();
  // From state, not from the answer: a save that ends after the editor closed names nothing.
  useEffect(() => {
    pageOpen(stored);
  }, [stored, pageOpen]);

  const saveAs = (claim: string | null): void => {
    if (!valid || state.status === 'saving') {
      return;
    }
    const write = toPageWrite(draft, siteId);
    save(async () => {
      if (page === null) {
        onCreated(await api.createSitePage(write));
        return;
      }
      try {
        setStored(await updateSitePage(api, page.id, write, claim));
      } catch (error: unknown) {
        const since = savedSince(error);
        if (since === null) {
          throw error;
        }
        setConflict(since);
        throw new Error(notSaved, { cause: error });
      }
      setConflict(null);
      dispatch({ type: 'markSaved' });
    });
  };

  const showTheirs = (): void => {
    if (page === null) {
      return;
    }
    setResolving(true);
    api.getSitePage(page.id).then(
      (theirs) => {
        setResolving(false);
        setConflict(null);
        setStored(theirs);
        dispatch({ type: 'loadPage', page: theirs, saved: true });
      },
      () => {
        setResolving(false);
      },
    );
  };

  return {
    state,
    stored,
    conflict,
    resolving,
    save: () => {
      saveAs(stored?.revision ?? null);
    },
    showTheirs,
    keepMine: () => {
      const claim = conflict?.revision ?? null;
      setConflict(null);
      saveAs(claim);
    },
    dismiss: () => {
      setConflict(null);
    },
  };
};
