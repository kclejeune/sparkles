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

test.each([null, { ...list, peers: [] }])('no switcher without published peers', async (info) => {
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
