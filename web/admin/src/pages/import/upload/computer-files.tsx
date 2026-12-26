/**
 * Files from this computer on a files screen of either mode. Uploads land in
 * the import's staging area, which the plan reads only as a staging source
 * (`docs/import-v2.md`, "Words"), so the first file that arrives adds one.
 * Changes of the files then look at them again, once the plan that reads them
 * is saved. A look reads every file, not only the new one, so files that
 * arrive one after the other share looks: the first arrival and the last look
 * at once, and those between at most every `LOOK_EVERY_MS`.
 */
import { useCallback, useEffect, useRef } from 'react';
import type { ReactElement } from 'react';
import type { ImportPlan } from '../../../api/import-plan';
import { importApi } from '../../../api/import-routes';
import { useDraft } from '../draft-context';
import { UploadFiles } from './upload-files';

const hasStaging = (plan: ImportPlan): boolean => plan.sources.some((source) => source.kind === 'staging');

/** The plan with a staging source, under the first `s<n>` id no source has. */
export const withStaging = (plan: ImportPlan): ImportPlan => {
  if (hasStaging(plan)) {
    return plan;
  }
  const taken = new Set(plan.sources.map((source) => source.id));
  let n = 1;
  while (taken.has(`s${String(n)}`)) {
    n += 1;
  }
  return { ...plan, sources: [...plan.sources, { id: `s${String(n)}`, kind: 'staging' }] };
};

/** How old the counts may grow while files are still on their way. */
export const LOOK_EVERY_MS = 30_000;

export const ComputerFiles = ({ lookAgain }: { readonly lookAgain: () => void }): ReactElement | null => {
  const draft = useDraft();
  const reads = hasStaging(draft.detail.plan);
  const { id } = draft;
  /** A change no look has counted yet. */
  const unseen = useRef(false);
  const moving = useRef(false);
  const lookedAt = useRef(0);
  const timer = useRef<number | undefined>(undefined);
  const look = (): void => {
    window.clearTimeout(timer.current);
    if (!reads || !unseen.current) {
      return;
    }
    const wait = moving.current ? lookedAt.current + LOOK_EVERY_MS - Date.now() : 0;
    if (wait > 0) {
      timer.current = window.setTimeout(() => { latest.current.look(); }, wait);
      return;
    }
    unseen.current = false;
    lookedAt.current = Date.now();
    lookAgain();
  };
  const latest = useRef({ look, reads });
  latest.current = { look, reads };
  useEffect(() => {
    latest.current.look();
  }, [reads]);
  useEffect(() => {
    // A closing tab drops an ordinary request; the browser finishes this one.
    const closing = (): void => {
      if (latest.current.reads && unseen.current) {
        unseen.current = false;
        void importApi.scan(id, { keepalive: true }).catch(() => undefined);
      }
    };
    window.addEventListener('pagehide', closing);
    return () => {
      window.removeEventListener('pagehide', closing);
      // Leaving the screen stops the sending, so nothing later would count these.
      moving.current = false;
      latest.current.look();
    };
  }, [id]);
  const onMoving = useCallback((now: boolean): void => {
    moving.current = now;
    latest.current.look();
  }, []);
  if (draft.detail.status !== 'draft') {
    return null;
  }
  const changed = (): void => {
    unseen.current = true;
    if (reads) {
      look();
      return;
    }
    draft.change(withStaging);
  };
  return <UploadFiles importId={draft.id} onFilesChanged={changed} onMoving={onMoving} />;
};
