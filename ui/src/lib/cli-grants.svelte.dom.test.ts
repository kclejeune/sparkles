// The two CLI approval pages share the token grant editor. Even a response
// already queued when the caller changes must belong to the old approval.
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { flushSync, mount, unmount } from 'svelte';
import { afterAll, beforeAll, expect, test, vi } from 'vitest';
import Device from '../routes/cli/device/+page.svelte';
import Authorize from '../routes/cli/authorize/+page.svelte';
import { auth } from './auth.svelte';
import {
  button,
  choose,
  reply,
  settle,
  signIn,
  simOptions,
  SimServer,
  type Request,
} from './auth-sim';

const location = $state({ url: new URL('http://localhost/ui/cli/device') });
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return location.url;
    },
  },
}));

class CliServer extends SimServer {
  writes: Request[] = [];
  lookups = 0;
  refusal = 0;
  constructor() {
    super(['wiki', 'notes']);
    this.caller = { name: 'alice', grant: 'admin' };
    this.honorsAbort = false;
  }
  protected answer(request: Request) {
    if (request.method === 'GET') {
      this.lookups++;
      if (this.refusal) return reply({ error: 'refused' }, this.refusal);
      return reply({
        userCode: request.path.split('/').at(-1),
        label: this.confirmed?.name + '-private',
        status: 'pending',
      });
    }
    if (!this.confirmed) this.faults.push(request.path);
    this.writes.push(request);
    return reply({ approved: true, redirect: 'http://127.0.0.1:3000/callback' });
  }
}
let server = new CliServer();
beforeAll(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  vi.spyOn(window.location, 'assign').mockImplementation(() => {});
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});
afterAll(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const decisions = ['Authorize device', 'Deny', 'Authorize CLI'] as const;
type Decision = (typeof decisions)[number];
async function open(decision: Decision, hold = false) {
  server = new CliServer();
  vi.mocked(window.location.assign).mockClear();
  const loopback = decision === 'Authorize CLI';
  location.url = new URL(
    'http://localhost/ui/cli/' +
      (loopback
        ? 'authorize?port=3000&state=one&code_challenge=' + 'a'.repeat(43)
        : 'device?code=ABCD-EFGH'),
  );
  await signIn(server);
  server.holding = hold;
  const component = mount(loopback ? Authorize : Device, { target: document.body });
  await settle(server);
  return async () => {
    await unmount(component);
    server.releaseAll();
    await settle(server);
    document.body.replaceChildren();
  };
}

function decide(label: Decision) {
  const b = button(label);
  b.click();
  b.click();
}
for (const label of decisions) {
  test(`${label} sends one decision`, async () => {
    const close = await open(label);
    try {
      decide(label);
      await settle(server);
      expect(server.writes).toHaveLength(1);
    } finally {
      await close();
    }
  });
  test(`${label} stops before fetch if another caller check starts`, async () => {
    const close = await open(label);
    try {
      decide(label);
      void auth.recheck();
      await settle(server);
      expect(server.writes).toEqual([]);
      expect(button(label)).toBeUndefined();
    } finally {
      await close();
    }
  });
}

test('a device lookup answered out of order cannot replace the current grant', async () => {
  const close = await open('Authorize device', true);
  try {
    server.holding = false;
    server.caller = { name: 'bob', grant: 'read' };
    await signIn(server);
    expect(document.body.textContent).toContain('bob-private');
    server.releaseAll();
    await settle(server);
    expect(document.body.textContent).not.toContain('alice-private');
    expect(document.body.textContent).toContain('bob-private');
  } finally {
    await close();
  }
});

propTest(
  'the CLI receives only the scope chosen for this caller and this request',
  { ...simOptions, maxRuns: 55 },
  property(
    gen.constantFrom(...decisions),
    gen.constantFrom('caller', 'grant', 'request', 'same'),
    gen.array(gen.record({ wiki: gen.bool(), level: gen.int(0, 3) }), {
      minLength: 1,
      maxLength: 7,
    }),
    gen.constantFrom(200, 403, 500),
    async (label, ending, edits, status, cx) => {
      const close = await open(label);
      try {
        document.querySelector<HTMLInputElement>('input[value=custom]')!.click();
        flushSync();
        const datasets: Record<string, string> = {};
        for (const { wiki, level } of edits) {
          const ds = wiki ? 'wiki' : 'notes';
          choose(document.querySelector(`select[aria-label="Level on ${ds}"]`), level);
          if (level) datasets[ds] = ['', 'read', 'write', 'admin'][level];
          else delete datasets[ds];
          flushSync();
        }
        server.holding = true;
        decide(label);
        await settle(server);
        expect(server.writes).toHaveLength(1);
        expect(server.faults).toEqual([]);
        if (label !== 'Deny') {
          const body = server.writes[0].body as {
            datasets: Record<string, string>;
            server: string[];
          };
          expect(body.datasets).toEqual(datasets);
          expect(body.server).toEqual([]);
        }
        server.holding = false;
        if (ending === 'request') {
          const url = new URL(location.url);
          url.searchParams.set(
            label === 'Authorize CLI' ? 'state' : 'code',
            label === 'Authorize CLI' ? 'two' : 'EFGH-ABCD',
          );
          location.url = url;
        } else if (ending !== 'same') {
          server.caller = { name: ending === 'caller' ? 'bob' : 'alice', grant: 'read' };
          await signIn(server);
        }
        await settle(server);
        server.release(0, status === 200 ? undefined : status);
        await settle(server);
        if (ending !== 'same') {
          cx.collect('superseded');
          expect(document.querySelector<HTMLInputElement>('input[value=all]')?.checked).toBe(true);
          expect(document.querySelector('[role=alert]')).toBeNull();
          expect(button(label)).toBeDefined();
        }
        expect(window.location.assign).toHaveBeenCalledTimes(
          ending === 'same' && label === 'Authorize CLI' && status === 200 ? 1 : 0,
        );
      } finally {
        await close();
      }
    },
  ).cover('superseded', 20),
);

test.each([401, 403])('device lookup paces repeated %i answers and recovers', async (status) => {
  const close = await open('Authorize device', true);
  try {
    server.holding = false;
    server.refusal = status;
    server.release(0, status);
    await settle(server);
    if (status === 401) {
      server.answerRead();
      await settle(server);
      expect(server.lookups).toBe(2);
      server.answerRead();
      await settle(server);
      expect(auth.reader).toBeNull();
      vi.advanceTimersByTime(999);
      await settle(server);
      expect(server.lookups).toBe(2);
      server.refusal = 0;
      vi.advanceTimersByTime(1);
    } else {
      vi.advanceTimersByTime(60000);
      await settle(server);
      expect(server.lookups).toBe(1);
      expect(button('Authorize device')).toBeUndefined();
      server.refusal = 0;
      button('Continue').click();
    }
    await settle(server);
    expect(button('Authorize device')).toBeDefined();
  } finally {
    await close();
  }
});

test('a late device refusal cannot invalidate the next grant', async () => {
  const close = await open('Authorize device', true);
  try {
    server.holding = false;
    server.caller = { name: 'bob', grant: 'read' };
    await signIn(server);
    server.release(0, 401);
    await settle(server);
    expect(server.heldReads).toEqual([]);
    expect(document.body.textContent).toContain('bob-private');
  } finally {
    await close();
  }
});
