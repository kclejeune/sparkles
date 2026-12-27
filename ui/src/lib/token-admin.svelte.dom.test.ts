// Exercise the real auth store and HTTP client. Hold responses even after abort so
// a queued success or failure can arrive after the page has moved on.
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, test, vi } from 'vitest';
import Tokens from '../routes/admin/tokens/+page.svelte';
import { auth } from './auth.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({ page: { url: new URL('http://localhost/ui/admin/tokens') } }));

const path = '/$/auth/tokens';
const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const caller = (name: string) =>
  reply({
    authEnabled: true,
    principal: { kind: 'user', name },
    method: 'session',
    server: name === 'alice' ? ['server-admin'] : [],
    datasets: { wiki: 'read' },
    canMintTokens: name === 'alice',
    csrfToken: name,
    logout: true,
  });
const button = (label: string) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);
const toggle = () => document.querySelector<HTMLInputElement>('header input[type=checkbox]');
const row = () => document.querySelector('tbody strong')?.textContent;
async function settle() {
  await new Promise((resolve) => setImmediate(resolve));
  flushSync();
}

async function open() {
  const requests: { url: string; init: RequestInit; resolve: (r: Response) => void }[] = [];
  let who: PromiseWithResolvers<Response> | undefined;
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    if (url === '/$/auth/config') return reply({ enabled: true });
    if (url === '/$/whoami') return who?.promise ?? caller('alice');
    const { promise, resolve } = Promise.withResolvers<Response>();
    requests.push({ url, init, resolve });
    return promise;
  });
  await auth.ensure();
  await auth.load();
  const component = mount(Tokens, { target: document.body });
  await settle();
  return {
    requests,
    close: () => unmount(component),
    recheck() {
      who = Promise.withResolvers<Response>();
      void auth.recheck();
      return who.resolve;
    },
  };
}

afterEach(() => vi.unstubAllGlobals());

const actions = ['toggle', 'oldest', 'newest', 'fail', 'alice', 'bob'] as const;
propTest(
  'only the latest list for the confirmed caller and selected view can publish',
  { seed: 20261227, failureDir: 'none', maxRuns: 60, timeout: 30000 },
  property(
    gen.array(gen.constantFrom(...actions), { minLength: 1, maxLength: 25 }),
    async (steps) => {
      const page = await open();
      const { requests } = page;
      let admin = true;
      let all = false;
      let expected: string | undefined;
      let error = false;
      let latest = 0;
      let loading = true;
      const pending = [0];
      try {
        expect(requests.map((r) => r.url)).toEqual([path]);
        for (const step of steps) {
          if (step === 'toggle' && !admin) continue;
          if (step === 'toggle' || step === 'alice' || step === 'bob') {
            if (step === 'toggle') {
              all = !all;
              toggle()!.click();
            } else {
              const answer = page.recheck();
              await settle();
              expect(toggle()).toBeNull();
              expect(row()).toBeUndefined();
              expect(button('New token')).toBeUndefined();
              expect(requests).toHaveLength(latest + 1);
              admin = step === 'alice';
              all = false;
              answer(caller(step));
            }
            await settle();
            expected = undefined;
            loading = true;
            error = false;
            pending.push(++latest);
            expect(requests).toHaveLength(latest + 1);
            expect(requests[latest].url).toBe(path + (all ? '?all=true' : ''));
          } else {
            const id = step === 'oldest' ? pending.shift() : pending.pop();
            if (id === undefined) continue;
            const name = 'result-' + id;
            requests[id].resolve(
              step === 'fail'
                ? reply({ error: 'failed' }, 500)
                : reply({ tokens: [{ id: String(id), name, owner: 'owner' }] }),
            );
            await settle();
            if (id === latest) {
              loading = false;
              error = step === 'fail';
              expected = error ? undefined : name;
            }
          }
          expect(toggle()?.checked).toBe(admin ? all : undefined);
          expect(row()).toBe(expected);
          expect(button('Refresh')?.disabled).toBe(loading);
          expect(document.body.textContent?.includes('Could not load tokens.')).toBe(error);
          expect(document.querySelector('tbody')?.textContent?.includes('owner')).toBe(
            !!expected && all,
          );
        }
      } finally {
        await page.close();
      }
    },
  ),
);

test('a late all-owner success cannot replace a completed personal list', async () => {
  const { requests, close } = await open();
  try {
    toggle()!.click();
    await settle();
    toggle()!.click();
    await settle();
    requests[2].resolve(reply({ tokens: [{ id: '1', name: 'personal' }] }));
    await settle();
    requests[1].resolve(reply({ tokens: [{ id: '2', name: 'other' }] }));
    await settle();
    expect(row()).toBe('personal');
    expect(requests.map((r) => r.url)).toEqual([path, path + '?all=true', path]);
    expect(requests[1].init.signal?.aborted).toBe(true);
    button('Refresh')!.click();
    await settle();
  } finally {
    await close();
  }
  expect(requests.at(-1)?.init.signal?.aborted).toBe(true);
});

test('mint and revoke send exactly the chosen values and refresh the selected list', async () => {
  const { requests, close, recheck } = await open();
  try {
    toggle()!.click();
    await settle();
    requests[1].resolve(reply({ tokens: [{ id: 'a/b', name: 'old' }] }));
    await settle();
    button('Revoke')!.click();
    flushSync();
    document.querySelector<HTMLButtonElement>('dialog[open] button.solid')!.click();
    await settle();
    requests[2].resolve(reply({}));
    await settle();
    button('New token')!.click();
    flushSync();
    const name = document.querySelector<HTMLInputElement>('dialog[open] input.input')!;
    name.value = 'reports';
    name.dispatchEvent(new Event('input', { bubbles: true }));
    document.querySelector<HTMLInputElement>('input[value=custom]')!.click();
    flushSync();
    const metrics = [...document.querySelectorAll('dialog[open] label')].find(
      (label) => label.textContent?.trim() === 'metrics',
    )!;
    metrics.querySelector('input')!.click();
    await settle();
    button('Create token')!.click();
    await settle();
    expect(
      requests.map(({ url, init }) => [
        url,
        init.method ?? 'GET',
        init.body ? JSON.parse(String(init.body)) : null,
        new Headers(init.headers).get('X-Sparkles-CSRF'),
      ]),
    ).toEqual([
      [path, 'GET', null, null],
      [path + '?all=true', 'GET', null, null],
      [path + '/a%2Fb', 'DELETE', null, 'alice'],
      [path + '?all=true', 'GET', null, null],
      [
        path,
        'POST',
        { name: 'reports', datasets: {}, server: ['metrics'], expiresIn: '30d', via: 'ui' },
        'alice',
      ],
    ]);
    const answer = recheck();
    await settle();
    expect(requests[3].init.signal?.aborted).toBe(true);
    expect(requests[4].init.signal?.aborted).toBe(true);
    answer(caller('bob'));
    await settle();
    requests[4].resolve(reply({ id: 'new', token: 'alice-only' }));
    await settle();
    expect(document.body.textContent).not.toContain('alice-only');
    expect(requests.slice(5).map((r) => r.url)).toEqual([path]);
  } finally {
    await close();
  }
});

test('a superseded refusal cannot start a recheck or clear the current view', async () => {
  const { requests, close } = await open();
  try {
    toggle()!.click();
    await settle();
    requests[1].resolve(reply({ tokens: [{ id: '1', name: 'current' }] }));
    await settle();
    requests[0].resolve(reply({ error: 'expired' }, 401));
    await settle();
    expect(row()).toBe('current');
    expect(requests).toHaveLength(2);
  } finally {
    await close();
  }
});

test('a refused list rechecks the caller without retrying indefinitely', async () => {
  const { requests, close } = await open();
  try {
    const tenure = auth.tenure;
    requests[0].resolve(reply({ error: 'expired' }, 401));
    await settle();
    expect(tenure.aborted).toBe(true);
    expect(requests).toHaveLength(1);
    expect(document.body.textContent).toContain('Could not load tokens.');
    button('Refresh')!.click();
    await settle();
    expect(requests.map((r) => r.url)).toEqual([path, path]);
  } finally {
    await close();
  }
});
