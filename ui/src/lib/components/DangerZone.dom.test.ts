import { mount, unmount, tick } from 'svelte';
import { expect, test, vi } from 'vitest';
import { instances } from '$lib/instances.svelte';
import DangerZone from './DangerZone.svelte';

const native = vi.hoisted(() => ({ resetPreview: vi.fn(), resetCommit: vi.fn() }));
vi.mock('$lib/instances.svelte', async (original) => ({
  ...(await original<object>()),
  desktop: native,
}));

function show(reset?: boolean) {
  instances.list = {
    current: { id: 'desktop', name: 'desktop', environment: 'local', uiBase: './' },
    peers: [],
    reset,
  };
  const target = document.createElement('div');
  const component = mount(DangerZone, { target });
  return { component, target };
}

test.each([undefined, false])('no controls without an owned workspace (%s)', async (flag) => {
  const { target, component } = show(flag);
  expect(target.querySelector('button')).toBeNull();
  await unmount(component);
});

test('both actions wait for native consent, cancellation and errors permit retry', async () => {
  const { target, component } = show(true);
  const buttons = [...target.querySelectorAll('button')];
  expect(buttons.map((b) => b.textContent)).toEqual(['Reset Config…', 'Wipe Data…']);
  let resolve!: (response: Response) => void;
  native.resetPreview.mockReturnValueOnce(new Promise<Response>((done) => (resolve = done)));
  buttons[0].click();
  await tick();
  expect(buttons.every((b) => b.disabled)).toBe(true);
  expect(native.resetPreview).toHaveBeenCalledWith('config');
  resolve(new Response(null, { status: 204 }));
  await vi.waitFor(() => expect(target.textContent).toContain('Cancelled'));
  expect(native.resetCommit).not.toHaveBeenCalled();
  native.resetPreview.mockResolvedValue(Response.json({ id: 'once' }));
  native.resetCommit.mockResolvedValue(new Response(null, { status: 409 }));
  buttons[1].click();
  await vi.waitFor(() => expect(target.querySelector('[role=alert]')).toBeTruthy());
  expect(native.resetPreview).toHaveBeenCalledWith('wipe');
  expect(native.resetCommit).toHaveBeenCalledWith('once');
  expect(buttons.every((b) => !b.disabled)).toBe(true);
  await unmount(component);
});

test('an accepted restart keeps both actions disabled until the window closes', async () => {
  const { target, component } = show(true);
  const buttons = [...target.querySelectorAll('button')];
  native.resetPreview.mockClear().mockResolvedValue(Response.json({ id: 'accepted' }));
  native.resetCommit.mockResolvedValue(new Response(null, { status: 202 }));
  buttons[1].click();
  await vi.waitFor(() => expect(target.textContent).toContain('closing this workspace'));
  expect(buttons.every((button) => button.disabled)).toBe(true);
  buttons[0].click();
  expect(native.resetPreview).toHaveBeenCalledTimes(1);
  await unmount(component);
});
