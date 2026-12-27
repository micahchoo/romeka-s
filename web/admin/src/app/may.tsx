/**
 * What the signed-in user may write, so a page shows no control the server
 * refuses. `generated/access.json` is the answer of the server's own checks for
 * each role (`omeka-api`'s `write/access.rs`), so no page keeps a list of roles.
 *
 * Import this from a page, never from the shell: the table is not in the first load.
 */
import type { ReactElement, ReactNode } from 'react';
import type { User, UserId } from '../api/types';
import rules from '../generated/access.json';
import { useSession } from './auth';

type Written = keyof typeof rules;
type Act = 'create' | 'update' | 'delete';
type May = (act: Act, what: Written, owner?: UserId | null) => boolean;

/**
 * `owner` is the owner of the row an update or a delete changes. An unknown
 * session may do everything here: the caller holds a key and the server decides.
 */
export const may = (user: User | null, act: Act, what: Written, owner: UserId | null = null): boolean => {
  if (user === null) {
    return true;
  }
  const rule: { readonly any: readonly string[]; readonly own: readonly string[] } = rules[what][act];
  return rule.any.includes(user.role) || (rule.own.includes(user.role) && owner === user.id);
};

export const useMay = (): May => {
  const user = useSession();
  return (act, what, owner) => may(user, act, what, owner);
};

/**
 * A form its reader may not send: every control in it is disabled. The wrapper
 * has no box, so the page looks the same around it.
 */
export const ReadOnly = ({
  when,
  children,
}: {
  readonly when: boolean;
  readonly children: ReactNode;
}): ReactElement => (
  <fieldset disabled={when} style={{ display: 'contents' }}>
    {children}
  </fieldset>
);
