// Random sequences of what a person, the server and the network can do while the bundle dialog
// is open over the source catalog. Callers change, grants come and go, and answers arrive late
// and out of order. After every step:
//
// 1. An install goes on only for the caller who chose it, and not after a loss of access, even
//    when the access is back by the time the dialog has read the imports.
// 2. No bundle is installed unless the newest answer of the server confirmed the caller's write
//    access to the dataset since then, or after the dataset left the list.
// 3. A late answer of `whoami`, of the catalog or of a usage read changes nothing.
//
// The clone dialog and the withdrawal explorer have their own model in
// `auth-consent.svelte.dom.test.ts`. The expected state comes from a model of the server and
// its answers in this file, which shares no code with the dialog. The sequences come from fixed
// seeds. A failure names the seed and the steps that led to it.
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import { ping } from './api';
import { app } from './app.svelte';
import { callerSessionKey, type Level, type Whoami } from './auth';
import { auth } from './auth.svelte';
import BundleDialog from './components/sources/BundleDialog.svelte';
import SourceTaskCard from './components/sources/SourceTaskCard.svelte';
import { sourceCatalog } from './source-catalog.svelte';
import { forgetSourceTasks, retryOf, taskConcerns } from './source-tasks.svelte';
import { list, readOnly, resource, sourceTask, usage } from './sources-fixture';

vi.mock('$app/state', () => ({
  page: { url: new URL('http://test/ui/datasets/one') },
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn(async () => {}) }));

// Svelte reads the choice of a menu as its `:checked` option, a selector that happy-dom knows
// only for inputs.
const find = HTMLSelectElement.prototype.querySelector;
HTMLSelectElement.prototype.querySelector = function (this: HTMLSelectElement, query: string) {
  return query === ':checked'
    ? ([...this.options].find((o) => o.selected) ?? null)
    : find.call(this, query);
} as typeof find;

const SEQUENCES = 100;
const STEPS = 30;

type User = 'ana' | 'ben';
const DATASETS = ['one', 'two'] as const;
const LEVELS: (Level | null)[] = [null, 'read', 'write', 'admin', 'admin', 'admin'];
/** mulberry32: a small generator with a seed. */
function random(seed: number) {
  let a = seed >>> 0;
  const next = () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
  };
  return {
    chance: (p: number) => next() < p,
    pick: <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!,
  };
}
type Random = ReturnType<typeof random>;

/** A request that waits for the test to answer it. */
type Waiting = {
  name: string;
  answer: (how: 'ok' | 'refused' | 'failed') => void;
};

const has = (who: Whoami | null, ds: string, need: Level) => {
  const order: (Level | undefined)[] = ['read', 'write', 'admin'];
  return !!who && order.indexOf(who.datasets[ds]) >= order.indexOf(need);
};

/** The server, and what the browser may believe of it. */
class World {
  // --- the server ---
  caller: User | null = 'ana';
  grants: Record<User, Record<string, Level | null>> = {
    ana: { one: 'admin', two: 'admin' },
    ben: { one: 'admin', two: 'write' },
  };
  sources: Record<User, boolean> = { ana: true, ben: true };
  waiting: Waiting[] = [];
  /** Answer aborted reads too, as when the answer was there before the abort. */
  deaf = false;
  /** Counts the answers, so that each one can be told from the others. */
  stamp = 0;

  // --- what the newest answers say ---
  who: Whoami | null = null;
  failed = false;
  checking = false;
  /** The `whoami` reads on the way. An outdated one may change nothing. */
  reads: { outdated: boolean }[] = [];
  /** The stamp that the first answer for the catalog's caller can have. */
  since = 0;
  /** The stamp of the newest read of the catalog and of each usage, and of its answer. */
  newest = new Map<string, { asked: number; answered: number }>();

  /** The dataset of an install that was chosen and may still be sent. */
  installing: string | null = null;
  /** What was sent, to see that the sequences reach the request at all. */
  bundles = 0;
  problems: string[] = [];

  identity(): Whoami {
    const user = this.caller;
    const grants = user ? this.grants[user] : {};
    return {
      authEnabled: true,
      principal: user ? { kind: 'user', name: user } : { kind: 'anonymous' },
      method: user ? 'session' : 'none',
      ...(user ? { csrfToken: `csrf-${user}` } : {}),
      server: [],
      datasets: Object.fromEntries(
        Object.entries(grants).filter((e): e is [string, Level] => e[1] !== null),
      ),
      canMintTokens: false,
      logout: true,
      // a stamp that no code reads, which tells this answer from the others
      expires: `stamp-${++this.stamp}`,
    };
  }

  /** A read that a later one of the same `key` replaces. */
  #replaceable(
    key: string,
    body: unknown,
    status: number,
    stamp: number,
    signal?: AbortSignal | null,
  ) {
    const answered = this.newest.get(key)?.answered ?? 0;
    this.newest.set(key, { asked: stamp, answered });
    const ok = () => {
      const now = this.newest.get(key)!;
      if (now.asked === stamp && status === 200) now.answered = stamp;
      return Response.json(body, { status });
    };
    return this.#wait(key, ok, signal);
  }

  /** Whether the newest answer of the server confirms `need` on `ds`. */
  confirms(ds: string, need: Level) {
    return !this.checking && !this.failed && has(this.who, ds, need);
  }

  #generation = 0;

  /** The caller is read again, by a read that starts now. */
  startRead() {
    this.#generation++;
    for (const r of this.reads) r.outdated = true;
    this.checking = true;
  }

  refuse() {
    if (this.who?.authEnabled) this.startRead();
  }

  expectThat(ok: boolean, problem: string) {
    if (!ok) this.problems.push(problem);
  }

  #wait(
    name: string,
    ok: () => Response,
    signal?: AbortSignal | null,
    after?: (how: 'ok' | 'refused' | 'failed') => void,
  ): Promise<Response> {
    const { promise, resolve, reject } = Promise.withResolvers<Response>();
    const generation = this.#generation;
    const entry: Waiting = {
      name,
      answer: (how) => {
        this.waiting = this.waiting.filter((w) => w !== entry);
        const response =
          how === 'ok'
            ? ok()
            : Response.json(
                { error: how === 'refused' ? 'sign in' : 'broken' },
                { status: how === 'refused' ? 401 : 500 },
              );
        if (after) after(how);
        // Only a current source request can invalidate this caller. Ping is
        // independent of the catalog and always checks again on refusal.
        else if (
          how === 'refused' &&
          (name === 'ping' || (generation === this.#generation && !signal?.aborted))
        )
          this.refuse();
        resolve(response);
      },
    };
    this.waiting.push(entry);
    signal?.addEventListener('abort', () => {
      if (this.deaf) return;
      this.waiting = this.waiting.filter((w) => w !== entry);
      reject(new DOMException('aborted', 'AbortError'));
    });
    return promise;
  }

  fetch = (input: RequestInfo | URL, init: RequestInit = {}): Promise<Response> => {
    const url = new URL(String(input), 'http://test');
    const path = url.pathname;
    const method = init.method ?? 'GET';
    const signal = init.signal;
    const now = (body: unknown) => Promise.resolve(Response.json(body));

    if (path === '/api/v1/auth/config') return now({ enabled: true, methods: ['password'] });
    if (path === '/api/v1/auth/me') {
      const read = { outdated: false };
      this.reads.push(read);
      const who = this.identity();
      return this.#wait(
        'whoami',
        () => Response.json(who),
        signal,
        (how) => {
          this.reads = this.reads.filter((r) => r !== read);
          if (read.outdated) return;
          this.checking = false;
          this.failed = how !== 'ok';
          if (how === 'ok') this.who = who;
        },
      );
    }
    if (path === '/api/v1/auth/logout') {
      this.caller = null;
      return now({ redirect: null });
    }
    if (path === '/api/v1/server/live') return this.#wait('ping', () => new Response('ok'), signal);
    if (path === '/api/v1/server/tasks') return now([]);
    if (path === '/api/v1/server/catalog/resources') {
      const stamp = ++this.stamp;
      const mine = ['v1', 'v2'].map((id) => ({
        ...(this.caller && this.sources[this.caller] ? resource(id) : readOnly(resource(id))),
        title: `stamp-${stamp}`,
      }));
      // a caller without a grant does not learn that there is a catalog
      return this.caller
        ? this.#replaceable('resources', list(mine, []), 200, stamp, signal)
        : this.#replaceable('resources', { error: 'none' }, 404, stamp, signal);
    }
    const used = /^\/api\/v1\/server\/catalog\/resources\/([^/]+)\/usage$/.exec(path);
    if (used) {
      const stamp = ++this.stamp;
      const answer = { ...usage(resource(used[1]!)), logicalBytes: stamp };
      return this.#replaceable(`usage of ${used[1]}`, answer, 200, stamp, signal);
    }
    if (path.endsWith('/lock')) {
      const pin = { pin: { resource: 'v1' } };
      return this.#wait('lock', () => Response.json({ root: pin, imports: [] }), signal);
    }
    const bundle = /^\/api\/v1\/datasets\/(\w+)\/catalog\/resources\/v1\/versions\/1\/bundle$/.exec(
      path,
    );
    if (bundle && method === 'POST') {
      const ds = bundle[1]!;
      this.bundles++;
      this.expectThat(this.installing === ds, `bundle installed in ${ds} without consent`);
      this.expectThat(this.confirms(ds, 'write'), `bundle installed in ${ds} unconfirmed`);
      this.installing = null;
      return this.#wait('bundle', () => Response.json(sourceTask({ id: '8' })), signal);
    }
    this.problems.push(`unexpected request: ${method} ${path}${url.search}`);
    return now(null);
  };
}

/** Let the promises of a step, and the effects that they cause, run to the end. */
async function settle() {
  for (let i = 0; i < 3; i++) {
    await new Promise((done) => setImmediate(done));
    flushSync();
  }
}

/** Give the page a list of datasets. */
function listed(names: readonly string[]) {
  app.datasets = names.map((name) => ({ name }) as (typeof app.datasets)[number]);
}

function start(world: World) {
  const bundle = {
    id: 'v1',
    version: '1',
    resources: ['v1'],
    onclose: () => {},
  };

  const root = document.body.appendChild(document.createElement('div'));
  const mounted = mount(BundleDialog, { target: root, props: bundle });
  // as the layout does it
  const stopLayout = $effect.root(() => {
    const session = $derived(auth.loaded ? callerSessionKey(auth.who) : null);
    $effect(() => {
      if (!auth.loaded) return;
      if (sourceCatalog.use(session)) {
        forgetSourceTasks();
        world.since = world.stamp + 1;
      }
      void sourceCatalog.refresh();
    });
    $effect(() => sourceCatalog.readUsage(sourceCatalog.resources.map((r) => r.id)));
  });

  const install = () =>
    [...root.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Install')!;
  const menu = () => root.querySelector('select')!;
  const submit = () =>
    root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));

  function check() {
    const problems = world.problems;
    const expectThat = (ok: boolean, problem: string) => ok || problems.push(problem);
    if (world.installing && !world.confirms(world.installing, 'write')) world.installing = null;
    const chosen = menu().value;
    expectThat(
      install().disabled || world.confirms(chosen, 'write'),
      `the bundle can be installed in ${JSON.stringify(chosen)}`,
    );

    expectThat(auth.rechecking === world.checking, `rechecking is ${auth.rechecking}`);
    expectThat(
      auth.who?.expires === world.who?.expires,
      `the caller is ${auth.who?.expires} and not ${world.who?.expires}`,
    );
    expectThat((auth.error !== null) === world.failed, `the caller's error is ${auth.error}`);
    const current = (key: string, stamp: number) => {
      expectThat(stamp >= world.since, `the ${key} are those of an earlier caller`);
      const newest = world.newest.get(key)?.answered ?? 0;
      expectThat(stamp >= newest, `the ${key} are of ${stamp}, older than ${newest}`);
    };
    for (const r of sourceCatalog.resources) {
      current('resources', Number(r.title.replace('stamp-', '')));
      const read = sourceCatalog.usage(r.id).data?.logicalBytes;
      if (read !== undefined) current(`usage of ${r.id}`, read);
    }
  }

  /** The steps, more often those that lead to a request. */
  const steps: [weight: number, name: string, run: (r: Random) => string | void | Promise<void>][] =
    [
      // --- the network ---
      [
        12,
        'answer',
        (r) => {
          if (!world.waiting.length) return 'nothing';
          const w = r.pick(world.waiting);
          const how = r.chance(0.85) ? 'ok' : r.pick(['refused', 'failed'] as const);
          w.answer(how);
          return `${w.name} ${how}`;
        },
      ],
      [
        18,
        'answer everything',
        (r) => {
          const names: string[] = [];
          while (world.waiting.length) {
            const w = r.pick(world.waiting);
            names.push(w.name);
            w.answer('ok');
          }
          return names.join(', ');
        },
      ],
      [
        8,
        'answer the caller',
        (r) => {
          const reads = world.waiting.filter((w) => w.name === 'whoami');
          if (!reads.length) return 'nothing';
          r.pick(reads).answer(r.chance(0.93) ? 'ok' : 'failed');
        },
      ],
      // --- the caller ---
      [
        2,
        'recheck',
        () => {
          if (!world.checking && !world.failed) world.startRead();
          void auth.recheck();
        },
      ],
      [
        5,
        'recheck, answered at once',
        async () => {
          if (world.checking || world.failed) return;
          world.startRead();
          void auth.recheck();
          await settle();
          check();
          world.waiting.find((w) => w.name === 'whoami')?.answer('ok');
        },
      ],
      [2, 'request', () => void ping().catch(() => {})],
      [
        3,
        'load',
        () => {
          world.startRead();
          void auth.load();
        },
      ],
      [
        2,
        'sign in as another',
        (r) => {
          world.caller = r.pick(['ana', 'ben'] as const);
          world.startRead();
          void auth.load();
          return world.caller;
        },
      ],
      [
        0.5,
        'sign out',
        () => {
          if (world.checking || !world.who) return 'not now';
          world.startRead();
          world.who = null;
          world.failed = false;
          void auth.logout();
        },
      ],
      [
        3,
        'change a grant',
        (r) => {
          const user = r.pick(['ana', 'ben'] as const);
          const name = r.pick(DATASETS);
          world.grants[user][name] = r.pick(LEVELS);
          world.sources[user] = r.chance(0.8);
          return `${user} ${name} ${world.grants[user][name]}`;
        },
      ],
      [
        1.5,
        'read the list of datasets',
        (r) => {
          const names = r.pick([DATASETS, DATASETS, ['one'], ['two']]);
          listed(names);
          // the choice ends with the dataset, even if the list has it again later
          if (world.installing && !names.some((n) => n === world.installing))
            world.installing = null;
          return names.join(', ');
        },
      ],
      // --- the bundle dialog ---
      [
        3,
        'choose a dataset',
        (r) => {
          const name = r.pick(DATASETS);
          menu().value = name;
          menu().dispatchEvent(new Event('change', { bubbles: true }));
          return name;
        },
      ],
      [
        6,
        'install',
        () => {
          if (install().disabled) {
            // a form can be sent without its button, which gives no consent
            submit();
            return 'not offered';
          }
          world.installing = menu().value;
          submit();
          return world.installing;
        },
      ],
      // --- the catalog ---
      [4, 'read the catalog', () => void sourceCatalog.refresh()],
      [4, 'read the usage', () => sourceCatalog.readUsage(['v1', 'v2'], true)],
    ];

  return {
    steps,
    check,
    stop: async () => {
      stopLayout();
      await unmount(mounted);
      document.body.replaceChildren();
    },
  };
}

function choice(steps: ReturnType<typeof start>['steps'], r: Random) {
  let at = 0;
  const table = steps.flatMap((s) =>
    Array.from({ length: Math.ceil(s[0] * 2) }, () => (at++ && s) || s),
  );
  return r.pick(table);
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.replaceChildren();
});

it('installs a bundle only for the confirmed caller who chose it', async () => {
  let bundles = 0;
  // the first load, which a request without a CSRF token waits for, as the layout starts it
  const first = new World();
  vi.stubGlobal('fetch', first.fetch);
  const loaded = auth.ensure();
  await settle();
  first.waiting[0]!.answer('ok');
  await loaded;
  for (let seed = 1; seed <= SEQUENCES; seed++) {
    const world = new World();
    const r = random(seed);
    world.deaf = r.chance(0.5);
    vi.stubGlobal('fetch', world.fetch);
    listed(DATASETS);
    sourceCatalog.use(null);
    sourceCatalog.reset();
    auth.who = null;
    auth.error = null;
    auth.loaded = false;
    world.startRead();
    void auth.load();
    const session = start(world);
    const trace: string[] = [];
    const verify = (when: string) => {
      session.check();
      if (world.problems.length)
        expect.fail(
          `seed ${seed}, ${when} step ${trace.length}:\n  ${world.problems.join('\n  ')}\n` +
            `after:\n  ${trace.join('\n  ')}`,
        );
    };
    // most sequences begin with everything read
    for (let reads = r.chance(0.8) ? 3 : 1; reads > 0; reads--) {
      await settle();
      for (const w of world.waiting) w.answer('ok');
    }
    await settle();
    verify('before');
    for (let i = 0; i < STEPS; i++) {
      const [, name, run] = choice(session.steps, r);
      trace.push(name);
      const what = await run(r);
      if (what) trace[trace.length - 1] += `: ${what}`;
      await settle();
      verify('in');
    }
    // let the reads that are left end, so that none of them reaches the next sequence
    for (let i = 0; world.waiting.length && i < 100; i++) {
      world.waiting[0]!.answer('ok');
      await settle();
    }
    verify('after');
    await session.stop();
    bundles += world.bundles;
  }
  // the sequences are worth nothing if they reach no request
  expect(bundles).toBeGreaterThan(SEQUENCES / 4);
}, 60_000);

/** What a request waits for: the import lock, a CSRF token, or its answer. */
type Held = 'lock' | 'token' | 'install';

/**
 * The dialog for a caller who may install in `one`, with every wait of an install in the hands
 * of the test. `until` answers the waits before the one that it names.
 */
async function dialogFor(user: User) {
  const waits = new Map<Held, () => void>();
  const wait = (name: Held) => new Promise<void>((done) => waits.set(name, done));
  const world = new World();
  const identity = (name: User): Whoami => {
    world.caller = name;
    // without a token in the answer, a change waits for the first load
    return { ...world.identity(), csrfToken: undefined };
  };
  let imports = ['v1'];
  let readable: string[] = [];
  const sent: string[] = [];
  vi.spyOn(auth, 'ensure').mockImplementation(() => wait('token'));
  vi.stubGlobal('fetch', async (input: string) => {
    const path = new URL(input, 'http://test').pathname;
    if (path === '/api/v1/auth/config') return Response.json({ enabled: true, methods: [] });
    if (path === '/api/v1/auth/me') return Response.json(auth.who);
    if (path === '/api/v1/server/tasks') return Response.json([]);
    if (path === '/api/v1/server/catalog/resources')
      return Response.json(
        list(
          ['v1', 'v2']
            .map((id) => resource(id))
            .map((r) => (readable.includes(r.id) ? readOnly(r) : r)),
        ),
      );
    if (path.endsWith('/lock')) {
      await wait('lock');
      const [root, ...rest] = imports.map((id) => ({ pin: { resource: id } }));
      return Response.json({ root, imports: rest });
    }
    sent.push(path);
    await wait('install');
    return Response.json(sourceTask({ id: `${sent.length}` }));
  });
  forgetSourceTasks();
  sourceCatalog.use(null);
  sourceCatalog.reset();
  auth.who = identity(user);
  auth.error = null;
  auth.loaded = true;
  listed(DATASETS);
  await sourceCatalog.refresh();

  const onclose = vi.fn();
  const root = document.body.appendChild(document.createElement('div'));
  const props = { id: 'v1', version: '1', resources: ['v1'], onclose };
  const mounted = mount(BundleDialog, { target: root, props });
  flushSync();
  const menu = root.querySelector('select')!;
  menu.value = 'one';
  menu.dispatchEvent(new Event('change', { bubbles: true }));
  flushSync();
  const answer = async (...names: Held[]) => {
    for (const name of names) {
      const done = waits.get(name);
      waits.delete(name);
      expect(done, `the attempt waits for the ${name}`).toBeDefined();
      done!();
      await settle();
    }
  };
  return {
    sent,
    onclose,
    answer,
    until: (held: Held) =>
      answer(...({ lock: [], token: ['lock'], install: ['lock', 'token'] } as const)[held]),
    install: async () => {
      root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
      await settle();
    },
    /** Finish the waits that are left, and count what was sent. */
    finish: async () => {
      while (waits.size) await answer([...waits.keys()][0]!);
      return sent.length;
    },
    error: () => root.querySelector('[role=alert]')?.textContent ?? '',
    become: (name: User) => (auth.who = identity(name)),
    imports: (ids: string[]) => (imports = ids),
    revoke: async (id: string) => {
      readable = [id];
      await sourceCatalog.refresh();
    },
    /** The task of the first request, as it looks after a failure. */
    failed: () => ({ ...sourceTask({ id: '1' }), state: 'failed' as const }),
    close: () => unmount(mounted),
  };
}

for (const held of ['lock', 'token'] as const) {
  it(`sends no install when the dataset leaves the list in the wait for the ${held}`, async () => {
    for (const back of [false, true]) {
      const dialog = await dialogFor('ana');
      await dialog.install();
      await dialog.until(held);
      listed(['two']);
      await settle();
      if (back) listed(DATASETS);
      await settle();
      expect(await dialog.finish()).toBe(0);
      expect(dialog.error()).toContain('Your access to the dataset changed');
      expect(dialog.onclose).not.toHaveBeenCalled();
      await dialog.close();
    }
  });

  it(`sends no install after its dialog went away in the wait for the ${held}`, async () => {
    const dialog = await dialogFor('ana');
    await dialog.install();
    await dialog.until(held);
    await dialog.close();
    expect(await dialog.finish()).toBe(0);
    expect(dialog.onclose).not.toHaveBeenCalled();
  });

  it(`sends no install after a loss of a source in the wait for the ${held}`, async () => {
    const dialog = await dialogFor('ana');
    // the version has an import that it did not have when the dialog opened
    dialog.imports(['v1', 'v2']);
    await dialog.install();
    await dialog.until(held);
    await dialog.revoke('v2');
    expect(await dialog.finish()).toBe(0);
    expect(dialog.error()).toContain('Your access to the source changed');
    await dialog.close();
  });

  it(`sends no retry for another caller than the one who chose it, in the wait for the ${held}`, async () => {
    const dialog = await dialogFor('ana');
    await dialog.install();
    expect(await dialog.finish()).toBe(1);
    expect(dialog.onclose).toHaveBeenCalledOnce();
    await dialog.close();
    // a retry outlives the dialog
    const again = retryOf(dialog.failed())!();
    await settle();
    expect(await dialog.finish()).toBe(2);
    await again;

    for (const change of [
      // the caller is read again, and the access is the same afterwards
      () => auth.recheck(),
      () => listed(['two']),
      () => dialog.revoke('v1'),
    ]) {
      const retry = retryOf(dialog.failed())!();
      const refused = expect(retry).rejects.toThrow('Your access');
      await settle();
      await dialog.until(held);
      await change();
      await settle();
      expect(await dialog.finish()).toBe(2);
      await refused;
      listed(DATASETS);
      await settle();
    }
  });
}

it('sends no install when the dataset is replaced before an effect can run', async () => {
  let created = 0;
  const replacements: (() => void)[] = [
    // the dataset leaves the list and returns at once
    () => {
      listed(['two']);
      listed(DATASETS);
    },
    // one list replaces the other, with another dataset of the same name
    () => {
      app.datasets = app.datasets.map((d) => ({ ...d, id: `${++created}` }));
    },
  ];
  for (const replace of replacements) {
    const dialog = await dialogFor('ana');
    await dialog.install();
    await dialog.until('token');
    replace();
    expect(await dialog.finish()).toBe(0);
    expect(dialog.error()).toContain('Your access to the dataset changed');
    // and the same for a retry
    await dialog.install();
    expect(await dialog.finish()).toBe(1);
    await dialog.close();
    const refused = expect(retryOf(dialog.failed())!()).rejects.toThrow('Your access');
    await settle();
    await dialog.until('token');
    replace();
    expect(await dialog.finish()).toBe(1);
    await refused;
  }
});

it('keeps an install when a new list has the same dataset', async () => {
  const dialog = await dialogFor('ana');
  await dialog.install();
  await dialog.until('token');
  app.datasets = app.datasets.map((d) => ({ ...d, quads: 5 }));
  expect(await dialog.finish()).toBe(1);
  await dialog.close();
});

it('offers no retry while the caller is read again', async () => {
  const dialog = await dialogFor('ana');
  await dialog.install();
  expect(await dialog.finish()).toBe(1);
  await dialog.close();
  const retry = vi.fn(retryOf(dialog.failed())!);
  const target = document.body.appendChild(document.createElement('div'));
  const card = mount(SourceTaskCard, { target, props: { task: dialog.failed(), retry } });
  flushSync();
  const button = [...target.querySelectorAll('button')].find((b) => b.textContent === 'Retry')!;
  expect(button.disabled).toBe(false);
  const reading = auth.recheck();
  // a click before the button changes is dropped while the caller is unconfirmed
  button.click();
  await settle();
  expect(retry).not.toHaveBeenCalled();
  await reading;
  await settle();
  expect(await dialog.finish()).toBe(1);

  const read = Promise.withResolvers<void>();
  const fetched = globalThis.fetch;
  vi.stubGlobal('fetch', async (...args: Parameters<typeof fetch>) => {
    if (String(args[0]).includes('whoami')) await read.promise;
    return fetched(...args);
  });
  void auth.recheck();
  flushSync();
  expect(button.disabled).toBe(true);
  const refused = expect(retry()).rejects.toThrow('Your access is being checked');
  // the next caller has the same access, and did not choose the retry
  dialog.become('ben');
  read.resolve();
  await settle();
  await refused;
  expect(button.disabled).toBe(false);
  expect(await dialog.finish()).toBe(1);
  await unmount(card);
});

it('gives a late answer of an install to nobody but its caller', async () => {
  const dialog = await dialogFor('ana');
  await dialog.install();
  await dialog.until('install');
  expect(dialog.sent).toHaveLength(1);
  dialog.become('ben');
  await settle();
  await dialog.finish();
  expect(dialog.onclose).not.toHaveBeenCalled();
  expect(taskConcerns(dialog.failed(), 'v1')).toBe(false);
  expect(retryOf(dialog.failed())).toBeNull();
  await dialog.close();
});

it('does not close another dialog with a late answer, and keeps the task', async () => {
  const dialog = await dialogFor('ana');
  await dialog.install();
  await dialog.until('install');
  await dialog.close();
  await dialog.finish();
  expect(dialog.onclose).not.toHaveBeenCalled();
  expect(retryOf(dialog.failed())).not.toBeNull();
});
