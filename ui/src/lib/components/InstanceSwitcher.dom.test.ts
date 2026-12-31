import { mount, unmount, tick } from 'svelte';
import { afterEach, expect, test, vi } from 'vitest';
import { app } from '$lib/app.svelte';
import type { ServerInstances } from '$lib/api';
import { confirmWrite, instances } from '$lib/instances.svelte';
import InstanceSwitcher from './InstanceSwitcher.svelte';

const list: ServerInstances = {
  current: { id: 'self', name: 'east', environment: 'prod', uiBase: './' },
  peers: [
    { id: 'qa', name: 'qa', environment: 'staging', uiBase: 'https://qa.test/graphs/ui/' },
    { id: 'dev', name: 'dev', environment: 'local', uiBase: 'https://dev.test/ui/' },
  ],
};

afterEach(() => {
  instances.list = null;
  vi.unstubAllGlobals();
});

test.each([
  null,
  { ...list, peers: [] },
  { ...list, peers: [{ ...list.peers[0], uiBase: 'javascript:alert(1)' }] },
])('no switcher without published peers', async (info) => {
  const target = document.createElement('div');
  const component = mount(InstanceSwitcher, { target, props: { instances: info } });
  expect(target.querySelector('button')).toBeNull();
  await unmount(component);
});

test('the button opens an ordered list of ordinary, referrer-free destination links', async () => {
  const target = document.body;
  const component = mount(InstanceSwitcher, { target, props: { instances: list } });
  const button = target.querySelector('button')!;
  expect(button.textContent).toContain('Production');
  button.click();
  await tick();
  const links = [...target.querySelectorAll('dialog a')];
  expect(links.map((a) => a.getAttribute('href'))).toEqual(list.peers.map((p) => p.uiBase));
  for (const a of links) {
    expect(a.textContent).toContain(a.getAttribute('href'));
    expect(a.getAttribute('rel')).toBe('noreferrer');
    expect(a.hasAttribute('data-sveltekit-reload')).toBe(true);
  }
  await unmount(component);
});

test('write confirmations name the serving deployment', () => {
  instances.list = list;
  const confirm = vi.fn(() => false);
  vi.stubGlobal('confirm', confirm);
  expect(confirmWrite('Delete?')).toBe(false);
  expect(confirm).toHaveBeenCalledWith('east · Production\n\nDelete?');
});

test.each([401, 403, 404])(
  'discovery failure %i hides stale destinations without blocking the shell',
  async (status) => {
    instances.list = list;
    const fetch = vi.fn(async () => new Response(null, { status }));
    vi.stubGlobal('fetch', fetch);
    await app.refreshInstances(new AbortController().signal);
    expect(fetch).toHaveBeenCalledWith(
      '/api/v1/server/instances',
      expect.objectContaining({ cache: 'no-store' }),
    );
    expect(app.instances).toBeNull();
  },
);

test('a stale discovery reply cannot overwrite a new list', async () => {
  instances.list = list;
  const controller = new AbortController();
  vi.stubGlobal('fetch', async () => {
    controller.abort();
    return Response.json({ ...list, peers: [] });
  });
  await app.refreshInstances(controller.signal);
  expect(app.instances?.peers).toHaveLength(2);
});

test('only absolute HTTPS and loopback HTTP workbenches become links', async () => {
  const valid = [
    'https://qa.test/graphs/ui/',
    'http://localhost:3030/ui/',
    'http://127.0.0.1/ui/',
    'http://[::1]/ui/',
  ];
  const unsafe = [
    'javascript:alert(1)',
    'data:text/html,bad',
    '//qa.test/ui/',
    '/ui/',
    'http://qa.test/ui/',
    'http://localhost.example.org/ui/',
    'http://localhost@other.test/ui/',
    'https://user:password@qa.test/ui/',
    'https://qa.test/ui/?token=secret',
    'https://qa.test/team/ui/graphs/ui/',
    'https://qa.test/team/%75i/graphs/ui/',
    'https://qa.test/graphs%2fui/ui/',
    'not a url',
  ];
  const peers = [...unsafe, ...valid].map((uiBase, i) => ({
    ...list.peers[0],
    id: String(i),
    uiBase,
  }));
  const target = document.body;
  const component = mount(InstanceSwitcher, { target, props: { instances: { ...list, peers } } });
  target.querySelector('button')!.click();
  await tick();
  expect([...target.querySelectorAll('dialog a')].map((a) => a.getAttribute('href'))).toEqual(
    valid,
  );
  await unmount(component);
});

test('a long deployment name leaves the modal environment and close button separate', async () => {
  const name = 'x'.repeat(63);
  instances.list = { ...list, current: { ...list.current, name } };
  const target = document.body;
  const component = mount(InstanceSwitcher, { target, props: { instances: instances.list } });
  target.querySelector('button')!.click();
  await tick();
  const badge = target.querySelector('dialog .badge')!;
  expect(badge.getAttribute('title')).toBe(name + ' · Production');
  expect(badge.querySelector('.name')?.textContent).toBe(name);
  expect(badge.textContent).toContain('Production');
  target.querySelector<HTMLButtonElement>('dialog button[aria-label="Close"]')!.click();
  await tick();
  expect(target.querySelector('dialog[open]')).toBeNull();
  await unmount(component);
});
