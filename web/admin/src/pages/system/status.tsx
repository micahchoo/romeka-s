/**
 * The state of the installation in words: the backup, the stored files and the jobs.
 *
 * `StatusAlerts` is the dashboard's: a line for each problem, and nothing when there is none.
 * `StatusSection` is the System page's: all three, well or not, and the control that says the
 * backups are made another way. The server answers administrators only, so nobody else asks.
 */
import { useState } from 'react';
import type { ReactElement } from 'react';
import { READS_STATUS, statusApi } from '../../api/status';
import type { BackupState, FilesState, JobsState, SystemStatus } from '../../api/status';
import { useSession } from '../../app/auth';
import { ErrorNotice } from '../../app/errors';
import { formatDateTime } from '../../app/format';
import { toError, useAsync } from '../../app/useAsync';
import { useTranslator } from '../../i18n';
import type { Translator } from '../../i18n';
import { status } from '../../i18n/namespaces/status';
import type { StatusMessages } from '../../i18n/namespaces/status';

/** One of the three, said. */
interface Said {
  readonly problem: boolean;
  readonly text: string;
  readonly note?: string;
  readonly href?: string;
}

type Words = Translator<keyof StatusMessages>;

const sayBackup = (backup: BackupState, { t, locale }: Words): Said => {
  const note = t('status.backupNote');
  switch (backup.state) {
    case 'good':
      return { problem: false, text: t('status.backupGood', { date: formatDateTime(backup.made, locale) }) };
    case 'old':
      return { problem: true, text: t('status.backupOld', { date: formatDateTime(backup.made, locale) }), note };
    case 'failed':
      return {
        problem: true,
        text: t('status.backupFailed', { date: formatDateTime(backup.at, locale) }),
        note: backup.why,
      };
    case 'unknown':
      return { problem: true, text: t('status.backupUnknown'), note };
    case 'new':
      return { problem: false, text: t('status.backupNew'), note };
    case 'elsewhere':
      return { problem: false, text: t('status.backupElsewhere') };
  }
};

const sayFiles = (files: FilesState, { t, number }: Words): Said => {
  switch (files.state) {
    case 'good':
      return {
        problem: false,
        text: files.looked === 0 ? t('status.filesNone') : t('status.filesGood', { count: number(files.looked) }),
      };
    case 'missing':
      return {
        problem: true,
        text: t('status.filesMissing', { missing: number(files.missing), count: number(files.looked) }),
        note: t('status.filesMissingNote'),
      };
    case 'silent':
      return { problem: true, text: t('status.filesSilent'), note: t('status.filesMissingNote') };
  }
};

const sayJobs = (jobs: JobsState, { t, locale }: Words): Said => {
  if (jobs.state === 'good') {
    return { problem: false, text: t('status.jobsGood') };
  }
  const date = formatDateTime(jobs.at, locale);
  return {
    problem: true,
    text: jobs.state === 'failed' ? t('status.jobsFailed', { date }) : t('status.jobsWaiting', { date }),
    href: `#/jobs/${String(jobs.job)}`,
  };
};

const Line = ({ said, words }: { readonly said: Said; readonly words: Words }): ReactElement => (
  <>
    {said.text}
    {said.note === undefined ? null : ` ${said.note}`}
    {said.href === undefined ? null : (
      <>
        {' '}
        <a href={said.href}>{words.t('status.jobsOpen')}</a>
      </>
    )}
  </>
);

/** The dashboard's lines. A status that cannot be read shows nothing: the page has its own notice. */
export const StatusAlerts = (): ReactElement | null =>
  READS_STATUS.has(useSession()?.role ?? '') ? <Alerts /> : null;

const Alerts = (): ReactElement | null => {
  const words = useTranslator(status);
  const state = useAsync(() => statusApi.read(), []);
  if (state.status !== 'ready') {
    return null;
  }
  const { backup, files, jobs } = state.data;
  const lines = [sayFiles(files, words), sayBackup(backup, words), sayJobs(jobs, words)].filter(
    (said) => said.problem,
  );
  return lines.length === 0 ? null : (
    <ul className="status-alerts">
      {lines.map((said) => (
        <li key={said.text}>
          <Line said={said} words={words} />
        </li>
      ))}
    </ul>
  );
};

/** The System page's section. */
export const StatusSection = (): ReactElement | null =>
  READS_STATUS.has(useSession()?.role ?? '') ? <Section /> : null;

const Section = (): ReactElement => {
  const words = useTranslator(status);
  const state = useAsync(() => statusApi.read(), []);
  return (
    <section aria-labelledby="status-title">
      <h2 id="status-title">{words.t('status.title')}</h2>
      {state.status === 'error' ? <ErrorNotice error={state.error} /> : null}
      {state.status === 'ready' ? <Three first={state.data} words={words} /> : null}
    </section>
  );
};

const Three = ({ first, words }: { readonly first: SystemStatus; readonly words: Words }): ReactElement => {
  const { t } = words;
  const [now, setNow] = useState(first);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const elsewhere = now.backup.state === 'elsewhere';
  const change = async (): Promise<void> => {
    setBusy(true);
    setFailed(null);
    try {
      setNow(await statusApi.setElsewhere(!elsewhere));
    } catch (error) {
      setFailed(toError(error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <dl>
        <dt>{t('status.backup')}</dt>
        <dd>
          <Line said={sayBackup(now.backup, words)} words={words} />{' '}
          {now.backup.state === 'good' ? null : (
            <button type="button" disabled={busy} onClick={() => void change()}>
              {elsewhere ? t('status.here') : t('status.elsewhere')}
            </button>
          )}
        </dd>
        <dt>{t('status.files')}</dt>
        <dd>
          <Line said={sayFiles(now.files, words)} words={words} />
        </dd>
        <dt>{t('status.jobs')}</dt>
        <dd>
          <Line said={sayJobs(now.jobs, words)} words={words} />
        </dd>
      </dl>
      {failed === null ? null : <p role="alert">{t('status.saveFailed', { message: failed })}</p>}
    </>
  );
};
