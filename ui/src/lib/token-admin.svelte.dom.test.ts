// Exercise the real auth store and HTTP client. Hold responses even after abort so
// a queued success or failure can arrive after the page has moved on.
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, test, vi } from 'vitest';
import Tokens from '../routes/admin/tokens/+page.svelte';
import { toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { choose } from './auth-sim';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({ page: { url: new URL('http://localhost/ui/admin/tokens') } }));

const path = '/api/v1/auth/tokens';
const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const caller = (name: string) =>
  reply({
    authEnabled: true,
    principal: { kind: 'user', name },
    method: 'session',
    server: name === 'alice' ? ['server-admin'] : [],
    datasets: { wiki: 'read', notes: 'write' },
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
  let checks = 0;
  function holdCaller() {
    who = Promise.withResolvers<Response>();
    return who.resolve;
  }
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    if (url === '/api/v1/auth/config') return reply({ enabled: true });
    if (url === '/api/v1/auth/me') {
      checks++;
      return who?.promise ?? caller('alice');
    }
    const { promise, resolve } = Promise.withResolvers<Response>();
    requests.push({ url, init, resolve });
    return promise;
  });
  await auth.ensure();
  await auth.load();
  checks = 0;
  toasts.items = [];
  const component = mount(Tokens, { target: document.body });
  await settle();
  return {
    requests,
    close: () => unmount(component),
    holdCaller,
    checks: () => checks,
    recheck() {
      const answer = holdCaller();
      void auth.recheck();
      return answer;
    },
  };
}

afterEach(() => vi.unstubAllGlobals());

const actions = ['toggle', 'oldest', 'newest', 'fail', 'recheck', 'alice', 'bob'] as const;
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
      let answer: ReturnType<typeof page.recheck> | undefined;
      try {
        expect(requests.map((r) => r.url)).toEqual([path]);
        for (const step of steps) {
          if (step === 'recheck') {
            answer ??= page.recheck();
            await settle();
            expect(requests[latest].init.signal?.aborted).toBe(true);
            checkLocked();
            continue;
          }
          if (step === 'toggle' && (!admin || answer)) continue;
          if (step === 'toggle' || step === 'alice' || step === 'bob') {
            if (step === 'toggle') {
              all = !all;
              toggle()!.click();
            } else {
              answer ??= page.recheck();
              await settle();
              checkLocked();
              expect(requests).toHaveLength(latest + 1);
              admin = step === 'alice';
              all = false;
              answer(caller(step));
              answer = undefined;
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
          if (answer) {
            checkLocked();
            expect(requests).toHaveLength(latest + 1);
            continue;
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

function checkLocked() {
  expect(toggle()).toBeNull();
  expect(row()).toBeUndefined();
  expect(button('New token')).toBeUndefined();
  expect(button('Refresh')?.disabled).toBe(true);
  expect(document.querySelector('dialog[open]')).toBeNull();
}

test('a failed caller check can be retried without enabling token operations', async () => {
  const page = await open();
  try {
    const failed = page.recheck();
    await settle();
    failed(reply({ error: 'directory unavailable' }, 503));
    await settle();
    checkLocked();
    expect(document.body.textContent).toContain('directory unavailable');
    const answer = page.holdCaller();
    button('Retry')!.click();
    await settle();
    checkLocked();
    expect(button('Retry')?.disabled).toBe(true);
    expect(page.checks()).toBe(2);
    expect(page.requests).toHaveLength(1);
    answer(caller('alice'));
    await settle();
    expect(document.body.textContent).not.toContain('directory unavailable');
    expect(button('New token')).toBeDefined();
    expect(page.requests.map((r) => r.url)).toEqual([path, path]);
  } finally {
    await page.close();
  }
});

const writes = ['mint', 'revoke'] as const;
type Write = (typeof writes)[number];

async function submitTwice(page: Awaited<ReturnType<typeof open>>, operation: Write) {
  page.requests[0].resolve(reply({ tokens: [{ id: 'item', name: 'sample' }] }));
  await settle();
  const mint = operation === 'mint';
  button(mint ? 'New token' : 'Revoke')!.click();
  flushSync();
  const submit = document.querySelector<HTMLButtonElement>(
    mint ? 'dialog[open] button.primary' : 'dialog[open] button.solid',
  )!;
  submit.click();
  submit.click();
  await settle();
  expect(submit.disabled).toBe(true);
  expect(document.querySelector('dialog[open] h2')?.textContent).toBe(
    mint ? 'New API token' : 'Revoke token?',
  );
  expect(page.requests).toHaveLength(2);
  const write = page.requests[1];
  expect(write.init.signal?.aborted).toBe(false);
  expect(write.url).toBe(mint ? path : path + '/item');
  expect(write.init.method).toBe(mint ? 'POST' : 'DELETE');
  return write;
}

const notice = (op: Write) =>
  op === 'mint' ? 'Could not create the token' : 'Could not revoke the token';

propTest(
  'token writes belong to the caller and modal that submitted them',
  { seed: 20261228, failureDir: 'none', maxRuns: 100, timeout: 30000 },
  property(
    gen.record({
      operation: gen.constantFrom(...writes),
      when: gen.constantFrom('refused', 'pending', 'replaced', 'unmounted'),
      status: gen.constantFrom(200, 401, 500),
      same: gen.bool(),
    }),
    async ({ operation, when, status, same }, cx) => {
      const page = await open();
      let mounted = true;
      try {
        const write = await submitTwice(page, operation);
        const refusal = when === 'refused';
        const returning = refusal && same ? 'alice' : 'bob';
        const answer = page.holdCaller();
        if (refusal) {
          cx.collect(operation + ' refused for ' + returning);
          write.resolve(reply({ error: 'private error' }, 401));
        } else if (when === 'unmounted') {
          cx.collect(operation + ' unmounted');
          await page.close();
          mounted = false;
        } else {
          void auth.recheck();
        }
        await settle();
        expect(write.init.signal?.aborted).toBe(true);
        expect(page.requests).toHaveLength(2);
        expect(page.checks()).toBe(mounted ? 1 : 0);
        if (mounted) checkLocked();
        expect(document.body.textContent).not.toContain(notice(operation));
        if (when === 'replaced') {
          answer(caller(returning));
          await settle();
          if (operation === 'revoke')
            cx.collect(status === 200 ? 'late revoke success' : 'late revoke failure');
        }
        if (!refusal) {
          write.resolve(
            status === 200
              ? reply({ id: 'issued', token: 'private token' })
              : reply({ error: 'private error' }, status),
          );
          await settle();
        }
        if (when === 'pending') checkLocked();
        if (refusal || when === 'pending') {
          answer(caller(returning));
          await settle();
        }
        expect(page.checks()).toBe(mounted ? 1 : 0);
        expect(page.requests.slice(2).map((r) => r.url)).toEqual(mounted ? [path] : []);
        expect(document.querySelector('dialog[open]')).toBeNull();
        expect(toasts.items).toHaveLength(0);
        expect(document.body.textContent).not.toContain('private');
        expect(document.body.textContent?.includes(notice(operation))).toBe(refusal && same);
      } finally {
        if (mounted) await page.close();
      }
    },
  )
    .cover('mint refused for alice', 1)
    .cover('revoke refused for alice', 1)
    .cover('mint refused for bob', 1)
    .cover('revoke refused for bob', 1)
    .cover('mint unmounted', 1)
    .cover('revoke unmounted', 1)
    .cover('late revoke success', 1)
    .cover('late revoke failure', 1),
);

for (const op of writes) {
  test(`a caller check between ${op} and fetch stops the request`, async () => {
    const page = await open();
    try {
      page.requests[0].resolve(reply({ tokens: [{ id: 'a', name: 'old' }] }));
      await settle();
      button(op === 'mint' ? 'New token' : 'Revoke')!.click();
      flushSync();
      document
        .querySelector<HTMLButtonElement>(
          'dialog[open] .actions .primary, dialog[open] .actions .solid',
        )!
        .click();
      const answer = page.recheck();
      await settle();
      expect(page.requests).toHaveLength(1);
      checkLocked();
      answer(caller('bob'));
      await settle();
      expect(page.requests[1].url).toBe(path);
    } finally {
      await page.close();
    }
  });
}

test.each([401, 403])(
  'a persistent %i leaves a manual retry, and a new grant recovers',
  async (status) => {
    const page = await open();
    try {
      for (let i = 0; i < 4; i++) {
        page.requests[i].resolve(reply({ error: 'refused' }, status));
        await settle();
        expect(page.requests).toHaveLength(i + 1);
        expect(page.checks()).toBe(status === 401 ? i + 1 : 0);
        expect(row()).toBeUndefined();
        button('Refresh')!.click();
        await settle();
      }
      page.requests[4].resolve(reply({ tokens: [{ id: 'ok', name: 'returned' }] }));
      await settle();
      expect(row()).toBe('returned');
    } finally {
      await page.close();
    }
  },
);

// Each request carries the generation of the caller who started it. Answers may
// arrive after any number of replacements, even after returning to that name.
const grantSteps = [
  'edit',
  'level',
  'metrics',
  'save',
  'revoke',
  'all',
  'answer',
  'refuse',
  'switch',
  'recheck',
] as const;
propTest(
  'custom token grants and revocations stay with the administrator who chose them',
  { seed: 20261229, maxRuns: 60, timeout: 30000, failureDir: 'none' },
  property(
    gen.array(
      gen.record({
        action: gen.constantFrom(...grantSteps),
        nth: gen.int(0, 3),
        latest: gen.bool(),
      }),
      { minLength: 8, maxLength: 30 },
    ),
    async (steps, cx) => {
      const page = await open();
      const { requests } = page;
      let admin = true;
      let generation = 0;
      let all = false;
      let latestList = 0;
      let expected: string | undefined;
      let secret: string | undefined;
      let levels: Record<string, string> = {};
      let metrics = false;
      const pending = [{ index: 0, generation }];
      const dialog = () => document.querySelector('dialog[open]');
      function edit() {
        button('New token')!.click();
        flushSync();
        document.querySelector<HTMLInputElement>('input[value=custom]')!.click();
        flushSync();
        levels = {};
        metrics = false;
      }
      try {
        edit();
        for (const { action, nth, latest } of steps) {
          const before = requests.length;
          let write: string | undefined;
          if (action === 'switch' || action === 'recheck') {
            const answer = page.recheck();
            await settle();
            checkLocked();
            generation++;
            if (action === 'switch') admin = !admin;
            all = false;
            expected = secret = undefined;
            answer(caller(admin ? 'alice' : 'bob'));
          } else if (action === 'answer' || action === 'refuse') {
            if (!pending.length) continue;
            const { index, generation: by } = pending.splice(latest ? -1 : 0, 1)[0];
            const request = requests[index];
            const name = 'row-' + index;
            const token = 'secret-' + index;
            const ok = action === 'answer';
            request.resolve(
              ok
                ? reply({ tokens: [{ name, id: name }], token, id: name })
                : reply({ error: 'refused' }, 403),
            );
            if (by === generation && ok) {
              if (index === latestList) expected = name;
              if (request.init.method === 'POST') secret = token;
            }
            if (by !== generation) cx.collect('late');
          } else if (action === 'edit' && admin && !dialog()) edit();
          else if (action === 'level' && button('Create token')) {
            const ds = latest ? 'wiki' : 'notes';
            choose(document.querySelector(`select[aria-label="Level on ${ds}"]`), nth);
            if (nth) levels[ds] = ['', 'read', 'write', 'admin'][nth];
            else delete levels[ds];
          } else if (action === 'metrics' && button('Create token')) {
            document.querySelector<HTMLInputElement>('dialog[open] .perms input')!.click();
            metrics = !metrics;
          } else if (action === 'all' && admin && !dialog()) {
            all = !all;
            toggle()!.click();
          } else if (
            action === 'save' &&
            button('Create token') &&
            !button('Create token')!.disabled
          ) {
            write = 'POST';
            button('Create token')!.click();
            button('Create token')!.click();
          } else if (action === 'revoke' && !dialog() && expected) {
            button('Revoke')!.click();
            flushSync();
            const confirm = document.querySelector<HTMLButtonElement>('dialog[open] button.solid')!;
            write = 'DELETE';
            confirm.click();
            confirm.click();
          } else if (secret && action === 'edit') {
            button('Done')!.click();
            secret = undefined;
          }
          await settle();
          const added = requests.slice(before);
          expect(
            added.filter((r) => r.init.method && r.init.method !== 'GET').map((r) => r.init.method),
          ).toEqual(write ? [write] : []);
          for (const [offset, r] of added.entries()) {
            const index = before + offset;
            pending.push({ index, generation });
            if (write) {
              expect(new Headers(r.init.headers).get('X-Sparkles-CSRF')).toBe(
                admin ? 'alice' : 'bob',
              );
              if (write === 'POST') {
                cx.collect('saved');
                expect(admin).toBe(true);
                const body = JSON.parse(String(r.init.body));
                expect(body.datasets).toEqual(levels);
                expect(body.server).toEqual(metrics ? ['metrics'] : []);
              } else expect(r.url).toBe(path + '/' + expected);
            } else {
              latestList = index;
              expected = undefined;
              expect(r.url).toBe(path + (all ? '?all=true' : ''));
            }
          }
          expect(row()).toBe(expected);
          expect(document.querySelector('.secret code')?.textContent).toBe(secret);
          expect(!!button('New token')).toBe(admin);
          expect(toggle()?.checked).toBe(admin ? all : undefined);
        }
      } finally {
        await page.close();
      }
    },
  )
    .cover('saved', 5)
    .cover('late', 5),
);

test('a returning caller with reduced grants chooses a fresh, bounded scope', async () => {
  const page = await open();
  try {
    button('New token')!.click();
    flushSync();
    document.querySelector<HTMLInputElement>('input[value=custom]')!.click();
    flushSync();
    choose(document.querySelector('select[aria-label="Level on wiki"]'), 3);
    document.querySelector<HTMLInputElement>('.perms input')!.click();
    await settle();
    const answer = page.recheck();
    await settle();
    checkLocked();
    const restricted = await caller('alice').json();
    answer(reply({ ...restricted, server: [] }));
    await settle();
    expect(toggle()).toBeNull();
    button('New token')!.click();
    flushSync();
    document.querySelector<HTMLInputElement>('input[value=custom]')!.click();
    flushSync();
    const wiki = document.querySelector<HTMLSelectElement>('select[aria-label="Level on wiki"]')!;
    expect([...wiki.options].map((o) => o.value)).toEqual(['', 'read']);
    expect(document.querySelector('.perms')).toBeNull();
    choose(document.querySelector('select[aria-label="Level on notes"]'), 2);
    await settle();
    button('Create token')!.click();
    await settle();
    const body = JSON.parse(String(page.requests.at(-1)!.init.body));
    expect(body.datasets).toEqual({ notes: 'write' });
    expect(body.server).toEqual([]);
  } finally {
    await page.close();
  }
});
