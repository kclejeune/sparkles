// Who the Clone dialog offers the job records to.
import { render } from 'svelte/server';
import { afterEach, expect, it } from 'vitest';
import type { Whoami } from './auth';
import { auth } from './auth.svelte';
import CloneDialog from './components/CloneDialog.svelte';

const caller = (level: 'read' | 'write' | 'admin'): Whoami => ({
  authEnabled: true,
  principal: { kind: 'user', name: 'alice' },
  method: 'basic',
  server: [],
  datasets: { wiki: level, other: 'admin' },
  canMintTokens: false,
  logout: false,
});
const dialog = (branch: string | null = null) =>
  render(CloneDialog, { props: { open: true, source: 'wiki', branch, hasInferences: true } }).body;
afterEach(() => {
  auth.who = null;
  auth.error = null;
});

it('offers them to an administrator of the source, with what becomes of the work', () => {
  auth.who = caller('admin');
  const html = dialog();
  expect(html).toContain('Copy job records');
  expect(html).toContain('Unfinished work waits paused in the clone');
  // off until it is asked for
  expect(html.match(/<input[^>]*aria-describedby[^>]*>/)?.[0]).not.toContain('checked');
  expect(dialog('main')).toContain('Copy job records');
  // only main has job records
  expect(dialog('topic')).not.toContain('Copy job records');
});

it('hides them from everyone else', () => {
  for (const level of ['read', 'write'] as const) {
    auth.who = caller(level);
    const html = dialog();
    expect(html).toContain('Include inferences');
    expect(html).not.toContain('job records');
  }
});

it('hides them until the server confirms the caller', () => {
  expect(dialog()).not.toContain('job records');
  auth.who = caller('admin');
  auth.error = 'the last check failed';
  expect(dialog()).not.toContain('job records');
  auth.error = null;
  expect(dialog()).toContain('Copy job records');
  // a server without sign-in names a local caller
  auth.who = { ...caller('read'), authEnabled: false, principal: { kind: 'local' } };
  expect(dialog()).toContain('Copy job records');
});
