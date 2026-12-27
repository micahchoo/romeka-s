/** What each role may write, as the generated table of the server's checks says (`src/app/may.tsx`). */
import { describe, expect, it } from 'vitest';
import { brandId } from '../src/api/parse';
import type { User, UserId } from '../src/api/types';
import { may } from '../src/app/may';

const ME = brandId<'UserId'>(1);
const OTHER = brandId<'UserId'>(2);

const person = (role: string): User => ({
  id: ME,
  apiUrl: 'http://localhost/api/users/1',
  types: ['o:User'],
  name: 'Person',
  email: 'person@example.com',
  created: '2026-10-16T09:00:00+00:00',
  role,
  isActive: true,
  localeSetting: null,
  lessons: { hidden: false, seen: [] },
  savedLists: [],
  adminLocale: null,
});

describe('may', () => {
  const update = (role: string, owner: UserId | null): boolean => may(person(role), 'update', 'items', owner);
  const remove = (role: string, owner: UserId | null): boolean => may(person(role), 'delete', 'items', owner);

  it('lets an author change and delete only what they own', () => {
    expect([update('author', ME), update('author', OTHER), update('author', null)]).toEqual([true, false, false]);
    expect([remove('author', ME), remove('author', OTHER)]).toEqual([true, false]);
  });

  it('lets a reviewer change any item and delete only their own', () => {
    expect([update('reviewer', OTHER), remove('reviewer', OTHER), remove('reviewer', ME)]).toEqual([true, false, true]);
  });

  it('lets a researcher write nothing, their own row included', () => {
    expect(may(person('researcher'), 'create', 'items')).toBe(false);
    expect([update('researcher', ME), remove('researcher', ME)]).toEqual([false, false]);
  });

  it('gives new fields to the admins alone, and a standard to a site admin who owns it', () => {
    expect(may(person('editor'), 'create', 'properties')).toBe(false);
    expect(may(person('site_admin'), 'create', 'properties')).toBe(true);
    expect(may(person('site_admin'), 'update', 'vocabularies', OTHER)).toBe(false);
    expect(may(person('site_admin'), 'update', 'vocabularies', ME)).toBe(true);
  });

  it('leaves the decision to the server when no session is known', () => {
    expect(may(null, 'delete', 'users', OTHER)).toBe(true);
  });
});
