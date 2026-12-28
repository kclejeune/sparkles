import { onMount } from 'svelte';
import { render } from 'svelte/server';
import { afterEach, expect, it, vi } from 'vitest';
import Backups from '../routes/admin/backups/+page.svelte';
import Storage from '../routes/admin/storage/+page.svelte';
import Tokens from '../routes/admin/tokens/+page.svelte';
import Sources from '../routes/sources/+page.svelte';
import { auth } from './auth.svelte';
import * as backups from './backups';
import type { Whoami } from './auth';
import { sourceCatalog } from './source-catalog.svelte';
import { list } from './sources-fixture';
import { LatestRun } from './supersede';

// Run the page's mount hook separately from the DOM hooks of its children.
vi.mock('svelte', async (original) => ({
  ...(await original<typeof import('svelte')>()),
  onMount: vi.fn(),
}));
vi.mock('./tasks.svelte', async (original) => ({
  ...(await original<typeof import('./tasks.svelte')>()),
  followTasks: () => () => {},
}));
vi.mock('$app/state', () => ({
  page: { url: new URL('http://localhost/ui/admin/backups?tab=policies'), params: {} },
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

const admin: Whoami = {
  authEnabled: true,
  principal: { kind: 'user', name: 'alice' },
  method: 'session',
  server: ['server-admin'],
  datasets: {},
  canMintTokens: true,
  logout: true,
};

afterEach(() => {
  auth.who = null;
  auth.error = null;
  auth.loaded = false;
  sourceCatalog.reset();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function checkPages(allowed: boolean) {
  expect(render(Backups).body.includes('id="panel-policies"')).toBe(allowed);
  expect(render(Tokens).body.includes('All tokens')).toBe(allowed);
  expect(render(Sources).body.includes('Store totals')).toBe(allowed);
  expect(render(Storage).body.includes('id="source-store"')).toBe(allowed);
}

function pendingCaller() {
  const reply = Promise.withResolvers<Response>();
  const fetch = vi.fn(async (path: string) => {
    if (path === '/api/v1/auth/me') return reply.promise;
    return Response.json({});
  });
  vi.stubGlobal('fetch', fetch);
  return { reply, fetch };
}

it('keeps admin reads off the page until the current caller is confirmed', async () => {
  const { reply, fetch } = pendingCaller();
  // A catalog probe from the previous session still says admin.
  sourceCatalog.phase = 'visible';
  sourceCatalog.access = list([]).access;
  checkPages(false);
  auth.who = admin;
  checkPages(true);
  const checking = auth.recheck();
  checkPages(false);
  reply.resolve(Response.json({ ...admin, server: [] }));
  await checking;
  checkPages(false);
  expect(fetch.mock.calls.map(([path]) => path).sort()).toEqual([
    '/api/v1/auth/config',
    '/api/v1/auth/me',
  ]);
});

it('does not fetch policies after a cached ensure while whoami is pending', async () => {
  const { reply, fetch } = pendingCaller();
  vi.spyOn(auth, 'ensure').mockResolvedValue();
  const repositories = vi.spyOn(backups, 'listRepositories').mockResolvedValue([]);
  auth.who = admin;
  const checking = auth.recheck();
  vi.mocked(onMount).mockClear();
  expect(render(Backups).body).not.toContain('id="panel-policies"');
  const stop = vi.mocked(onMount).mock.calls[0][0]();
  await vi.waitFor(() => expect(repositories).toHaveBeenCalled());
  expect(fetch.mock.calls.map(([path]) => path)).not.toContain('/api/v1/server/backups/policies');
  if (typeof stop === 'function') stop();
  reply.resolve(Response.json(admin));
  await checking;
});

// A response may already be queued when the view is retired. Deliberately let it
// arrive even when the transport was cancelled.
for (const { name, path, firstPage, start } of [
  {
    name: 'policy runs',
    path: '/api/v1/server/backups/policies',
    firstPage: { policies: [{ name: 'nightly' }] },
    start: (read: backups.AdminRead) => backups.allPolicyRuns(read),
  },
  {
    name: 'the next repository page',
    path: '/api/v1/server/backups/repositories/local/backups',
    firstPage: { backups: [], next: 'older' },
    start: (read: backups.AdminRead) => backups.allRepositoryBackups('local', read),
  },
]) {
  it.each(['recheck', 'revocation', 'reload', 'unmount'])(
    'does not fetch ' + name + ' after %s',
    async (reason) => {
      auth.who = admin;
      const { reply, fetch } = pendingCaller();
      const first = Promise.withResolvers<Response>();
      fetch.mockReturnValueOnce(first.promise);
      const requests = new LatestRun();
      requests.claim('read');
      const signal = requests.signal('read')!;
      const pending = start({ signal, active: () => auth.serverAdmin });
      await vi.waitFor(() =>
        expect(fetch).toHaveBeenCalledWith(path, expect.objectContaining({ signal })),
      );

      // Check the live grant even before the effect cleanup has aborted the signal.
      const checking = reason === 'recheck' || reason === 'revocation' ? auth.recheck() : null;
      const revoked = Response.json({ ...admin, server: [] });
      if (reason === 'revocation') {
        reply.resolve(revoked);
        await checking;
      }
      if (reason === 'reload') requests.claim('read');
      if (reason === 'unmount') requests.abortAll();
      first.resolve(Response.json(firstPage));
      try {
        await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
      } finally {
        reply.resolve(revoked);
        await checking;
      }
      const reads = fetch.mock.calls
        .map(([url]) => url)
        .filter((url) => !['/api/v1/auth/me', '/api/v1/auth/config'].includes(url));
      expect(reads).toEqual([path]);
    },
  );
}
