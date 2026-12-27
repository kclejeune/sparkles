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
    if (path === '/$/whoami') return reply.promise;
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
  expect(fetch.mock.calls.map(([path]) => path).sort()).toEqual(['/$/auth/config', '/$/whoami']);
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
  expect(fetch.mock.calls.map(([path]) => path)).not.toContain('/$/backup-policies');
  if (typeof stop === 'function') stop();
  reply.resolve(Response.json(admin));
  await checking;
});
