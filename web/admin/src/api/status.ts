/**
 * The installation's state: the backup, the stored files and the jobs (`GET /api/romeka/status`,
 * `crates/omeka-api/src/status.rs`). The server decides what is a problem; a screen only says it.
 */
import { api } from './client';
import { asCount, member } from './import-read';
import { asIdNumber, asRecord, asString, brandId } from './parse';
import type { Id, Parser, Path } from './types';

export type BackupState =
  | { readonly state: 'good' | 'old'; readonly made: string }
  | { readonly state: 'failed'; readonly at: string; readonly why: string }
  | { readonly state: 'unknown' | 'new' | 'elsewhere' };

export type FilesState =
  | { readonly state: 'good'; readonly looked: number }
  | { readonly state: 'missing'; readonly looked: number; readonly missing: number }
  | { readonly state: 'silent' };

export type JobsState =
  | { readonly state: 'good' }
  | { readonly state: 'failed' | 'waiting'; readonly job: Id<'JobId'>; readonly at: string };

export interface SystemStatus {
  readonly backup: BackupState;
  readonly files: FilesState;
  readonly jobs: JobsState;
}

const unknownState = (state: string, path: Path): Error =>
  new Error(`${path.join('.')}: unknown state ${state}`);

const parseBackup = (raw: unknown, path: Path): BackupState => {
  const object = asRecord(raw, path);
  const state = member(object, 'state', path, asString);
  switch (state) {
    case 'good':
    case 'old':
      return { state, made: member(object, 'made', path, asString) };
    case 'failed':
      return { state, at: member(object, 'at', path, asString), why: member(object, 'why', path, asString) };
    case 'unknown':
    case 'new':
    case 'elsewhere':
      return { state };
    default:
      throw unknownState(state, path);
  }
};

const parseFiles = (raw: unknown, path: Path): FilesState => {
  const object = asRecord(raw, path);
  const state = member(object, 'state', path, asString);
  switch (state) {
    case 'good':
      return { state, looked: member(object, 'looked', path, asCount) };
    case 'missing':
      return {
        state,
        looked: member(object, 'looked', path, asCount),
        missing: member(object, 'missing', path, asCount),
      };
    case 'silent':
      return { state };
    default:
      throw unknownState(state, path);
  }
};

const asJobId = (value: unknown, path: Path): Id<'JobId'> => brandId<'JobId'>(asIdNumber(value, path));

const parseJobs = (raw: unknown, path: Path): JobsState => {
  const object = asRecord(raw, path);
  const state = member(object, 'state', path, asString);
  switch (state) {
    case 'good':
      return { state };
    case 'failed':
      return { state, job: member(object, 'job', path, asJobId), at: member(object, 'at', path, asString) };
    case 'waiting':
      return { state, job: member(object, 'job', path, asJobId), at: member(object, 'since', path, asString) };
    default:
      throw unknownState(state, path);
  }
};

export const parseStatus: Parser<SystemStatus> = (raw, path = []) => {
  const object = asRecord(raw, path);
  return {
    backup: member(object, 'backup', path, parseBackup),
    files: member(object, 'files', path, parseFiles),
    jobs: member(object, 'jobs', path, parseJobs),
  };
};

/** The roles the server answers. */
export const READS_STATUS: ReadonlySet<string> = new Set(['global_admin', 'site_admin']);

export const statusApi = {
  async read(): Promise<SystemStatus> {
    return parseStatus(await api.requestJson('/api/romeka/status'));
  },
  /** Say whether the backups are made another way. Answers the new status. */
  async setElsewhere(elsewhere: boolean): Promise<SystemStatus> {
    return parseStatus(await api.writeJson('PUT', '/api/romeka/status/backup', { elsewhere }));
  },
};
