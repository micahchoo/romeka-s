/** The slug the admin shows for a title is the one the server makes (`omeka_core::site::slugify`). */
import { expect, it } from 'vitest';
import { slugFromTitle } from '../src/pages/sites/siteInfo';

/** The cases of `slugify_matches_upstream_site_slug_trait`. */
it.each([
  ['Welcome to the Site', 'welcome-to-the-site'],
  ['  Trim  Me!!  ', 'trim-me'],
  ['A_B', 'a-b'],
  ['Café — Über Ångström', 'cafe-uber-angstrom'],
  ['गोदान Godan 1936', 'godan-1936'],
  ['गोदान', ''],
])('%s gives %s', (title, slug) => {
  expect(slugFromTitle(title)).toBe(slug);
});
