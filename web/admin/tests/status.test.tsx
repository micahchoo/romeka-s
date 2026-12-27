/**
 * The installation's state on its two screens: the dashboard says only what is wrong, the System
 * page says all three and takes the word that the backups are made another way.
 */
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { brandId } from '../src/api/parse';
import { setSession } from '../src/api/session';
import type { User } from '../src/api/types';
import { StatusAlerts, StatusSection } from '../src/pages/system/status';
import { installFetch, jsonResponse, requestsFor, route } from './stub';

const user = (role: string): User => ({
  id: brandId<'UserId'>(1),
  apiUrl: 'http://localhost/api/users/1',
  types: ['o:User'],
  name: 'Reader',
  email: 'reader@example.com',
  created: '2026-10-16T09:00:00+00:00',
  role,
  isActive: true,
  localeSetting: null,
  lessons: { hidden: false, seen: [] },
  savedLists: [],
  adminLocale: null,
});

const well = {
  backup: { state: 'good', made: '2026-12-27T02:00:00Z' },
  files: { state: 'good', looked: 20 },
  jobs: { state: 'good' },
};

const unwell = {
  backup: { state: 'unknown' },
  files: { state: 'missing', looked: 20, missing: 20 },
  jobs: { state: 'failed', job: 7, at: '2026-12-26T02:00:00Z' },
};

afterEach(() => {
  setSession(null);
});

describe('status on the dashboard', () => {
  it('says each problem, with the way to the job', async () => {
    setSession(user('site_admin'));
    installFetch(route({ '/api/romeka/status': () => jsonResponse(unwell) }));
    render(<StatusAlerts />);

    const lines = await screen.findAllByRole('listitem');
    expect(lines).toHaveLength(3);
    expect(lines[0]).toHaveTextContent('20 of 20 stored files looked at are missing.');
    expect(lines[1]).toHaveTextContent('No backup is known.');
    expect(screen.getByRole('link', { name: 'Open the job' })).toHaveAttribute('href', '#/jobs/7');
  });

  it('says nothing when all is well', async () => {
    setSession(user('global_admin'));
    const fetchMock = installFetch(route({ '/api/romeka/status': () => jsonResponse(well) }));
    const { container } = render(<StatusAlerts />);

    await waitFor(() => {
      expect(requestsFor(fetchMock, '/api/romeka/status')).toHaveLength(1);
    });
    expect(container).toBeEmptyDOMElement();
  });

  it('does not ask for a person the server would refuse', () => {
    setSession(user('editor'));
    const fetchMock = installFetch(route({ '/api/romeka/status': () => jsonResponse(unwell) }));
    const { container } = render(<StatusAlerts />);

    expect(requestsFor(fetchMock, '/api/romeka/status')).toHaveLength(0);
    expect(container).toBeEmptyDOMElement();
  });
});

describe('status on the System page', () => {
  it('says all three when all is well', async () => {
    setSession(user('global_admin'));
    installFetch(route({ '/api/romeka/status': () => jsonResponse(well) }));
    render(<StatusSection />);

    expect(await screen.findByText(/^Last backup: /)).toBeInTheDocument();
    expect(screen.getByText('20 stored files looked at: all are there.')).toBeInTheDocument();
    expect(screen.getByText('No job failed in the last 7 days.')).toBeInTheDocument();
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('takes the word that the backups are made another way', async () => {
    setSession(user('global_admin'));
    const fetchMock = installFetch(
      route({
        '/api/romeka/status': () => jsonResponse(unwell),
        '/api/romeka/status/backup': () => jsonResponse({ ...unwell, backup: { state: 'elsewhere' } }),
      }),
    );
    render(<StatusSection />);

    fireEvent.click(await screen.findByRole('button', { name: 'Our backups are made another way' }));

    expect(await screen.findByText(/^Your backups are made another way\./)).toBeInTheDocument();
    expect(requestsFor(fetchMock, '/api/romeka/status/backup')[0]?.init?.body).toBe('{"elsewhere":true}');
    expect(screen.getByRole('button', { name: 'Check the backups here' })).toBeInTheDocument();
  });
});
