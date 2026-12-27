/**
 * The messages of the installation's state: the backup, the stored files and the jobs, on the
 * System page and, when one of them needs a person, on the dashboard.
 *
 * English is here, in the chunk of the routes that import it; every other locale is its own
 * chunk under `locales/`. Each locale file is typed `StatusMessages`, so a key added here and
 * missing there is a `tsc` error.
 */
import { defineNamespace } from '../../namespace';
import type { Table } from '../../namespace';

export const en = {
  'status.title': 'Is everything working?',
  'status.backup': 'Backup',
  'status.backupGood': 'Last backup: {date}.',
  'status.backupFailed': 'The backup of {date} failed.',
  'status.backupOld': 'There is no new backup since {date}.',
  'status.backupUnknown': 'No backup is known.',
  'status.backupNew': 'No backup is known yet.',
  'status.backupNote': 'Ask the person who looks after the server to make a backup each night.',
  'status.backupElsewhere': 'Your backups are made another way. They are not checked here.',
  'status.elsewhere': 'Our backups are made another way',
  'status.here': 'Check the backups here',
  'status.saveFailed': 'This was not saved: {message}',
  'status.files': 'Files',
  'status.filesNone': 'No files are stored yet.',
  'status.filesGood': '{count} stored files looked at: all are there.',
  'status.filesMissing': '{missing} of {count} stored files looked at are missing.',
  'status.filesMissingNote':
    'Add no files now: the disk that holds them may be off. Ask the person who looks after the server.',
  'status.filesSilent': 'The place that holds the files does not answer.',
  'status.jobs': 'Jobs',
  'status.jobsGood': 'No job failed in the last 7 days.',
  'status.jobsFailed': 'A job failed on {date}.',
  'status.jobsWaiting': 'A job waits since {date} and does not start.',
  'status.jobsOpen': 'Open the job',
} as const;

/** A complete table of this namespace, in one locale. */
export type StatusMessages = Table<keyof typeof en>;

export const status = defineNamespace('status', en, {
  es: () => import('./locales/es').then((module) => module.es),
  hi: () => import('./locales/hi').then((module) => module.hi),
  mr: () => import('./locales/mr').then((module) => module.mr),
  ml: () => import('./locales/ml').then((module) => module.ml),
  ta: () => import('./locales/ta').then((module) => module.ta),
  kn: () => import('./locales/kn').then((module) => module.kn),
  te: () => import('./locales/te').then((module) => module.te),
  ne: () => import('./locales/ne').then((module) => module.ne),
});
