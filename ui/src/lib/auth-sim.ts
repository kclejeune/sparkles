// The caller side of the randomized component tests (`*.dom.test.ts`), which run the real
// `AuthStore`, API client and components against a server at the `fetch` boundary. The server
// holds every answer to `/api/v1/auth/me` until the test gives it, and any other answer on
// request, so a sequence can deliver answers late, in any order, or not at all.
//
// `server.confirmed` is the caller the newest answer named, or null while it is read again.
// A subclass answers the paths of the components under test, and judges each request against
// it as the request arrives.

import { gen } from '@anomaly/tear/pbt';
import { flushSync } from 'svelte';
import type { Level, Whoami } from './auth';
import { auth } from './auth.svelte';

export type Name = 'alice' | 'bob' | 'anonymous';
export type Grant = Level | 'none' | 'server-admin';
/** `restricted` grants cover only some graphs of each dataset. */
export type Caller = { name: Name; grant: Grant; restricted?: boolean };
type Read = { caller: Caller; answer: (ok: boolean) => void };
export type Request = { method: string; url: URL; path: string; body: unknown };
type Waiting = Request & { answer: (refusal?: number) => void };

const RANK: Grant[] = ['none', 'read', 'write', 'admin', 'server-admin'];
export const may = (caller: Caller | null, need: Grant) =>
  caller !== null && RANK.indexOf(caller.grant) >= RANK.indexOf(need);

export const reply = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(status === 204 ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json', ...headers },
  });

export abstract class SimServer {
  caller: Caller = { name: 'alice', grant: 'server-admin' };
  reads: Read[] = [];
  heldReads: Read[] = [];
  /** Requests whose answers wait, oldest first, and whether new ones join them. */
  waiting: Waiting[] = [];
  holding = false;
  /** Whether an aborted request rejects. Otherwise its answer was already on the way. */
  honorsAbort = true;
  requests = 0;
  /** The caller's grants on the branches where they differ from those on main. */
  branches: Record<string, Grant> = {};
  /** The times the grants on a branch were asked for, and whether each of them is refused. */
  branchReads = 0;
  refusesBranches = false;
  /** What arrived although the test forbids it. */
  faults: string[] = [];

  constructor(readonly datasets: string[]) {}

  /** The answer to a request, as the caller the server knows as it arrives. */
  protected abstract answer(r: Request): Response;

  /** The caller of the published answer. Nobody is confirmed while a newer one is due. */
  get confirmed(): Caller | null {
    if (auth.rechecking || auth.error !== null || !auth.who) return null;
    return this.reads[Number(auth.who.csrfToken) - 1]?.caller ?? null;
  }

  fetch = async (path: string, init: RequestInit = {}): Promise<Response> => {
    const { signal } = init;
    if (this.honorsAbort) signal?.throwIfAborted();
    this.requests++;
    const url = new URL(path, 'http://localhost');
    if (url.pathname === '/api/v1/auth/config') return reply({ enabled: true });
    const branch = url.searchParams.get('branch');
    if (url.pathname === '/api/v1/auth/me' && branch === null) return this.#whoami();
    if (url.pathname === '/api/v1/refused') return reply({ error: 'sign in' }, 401);
    if (url.pathname === '/api/v1/auth/logout') {
      this.caller = { name: 'anonymous', grant: 'none' };
      return reply({ redirect: null });
    }
    const request: Request = {
      method: init.method ?? 'GET',
      url,
      path: decodeURIComponent(url.pathname),
      body: typeof init.body === 'string' ? JSON.parse(init.body) : null,
    };
    const response =
      url.pathname === '/api/v1/auth/me' ? this.#onBranch(branch!) : this.answer(request);
    if (!this.holding) return response;
    return new Promise((resolve, reject) => {
      const entry: Waiting = {
        ...request,
        answer: (refusal) => resolve(refusal ? reply({ error: 'refused' }, refusal) : response),
      };
      this.waiting.push(entry);
      if (!this.honorsAbort) return;
      signal?.addEventListener('abort', () => {
        this.waiting = this.waiting.filter((w) => w !== entry);
        reject(signal.reason);
      });
    });
  };

  /** What the caller may do on `branch`, as `?branch=` asks. */
  #onBranch(branch: string) {
    this.branchReads++;
    if (this.refusesBranches) return reply({ error: 'sign in' }, 401);
    const grant = this.branches[branch] ?? this.caller.grant;
    return reply({ ...this.#identity({ ...this.caller, grant }, this.reads.length), branch });
  }

  #whoami(): Promise<Response> {
    const { caller } = this;
    const seq = this.reads.length + 1;
    return new Promise((resolve) => {
      const read: Read = {
        caller,
        answer: (ok) =>
          resolve(ok ? reply(this.#identity(caller, seq)) : reply({ error: 'down' }, 500)),
      };
      this.reads.push(read);
      this.heldReads.push(read);
    });
  }

  #identity({ name, grant, restricted }: Caller, seq: number): Whoami {
    const level = grant === 'none' || grant === 'server-admin' ? null : grant;
    return {
      authEnabled: true,
      principal: name === 'anonymous' ? { kind: 'anonymous' } : { kind: 'user', name },
      method: 'session',
      // names the read, so that `confirmed` knows which answer was published
      csrfToken: String(seq),
      server: grant === 'server-admin' ? ['server-admin'] : [],
      datasets: level ? Object.fromEntries(this.datasets.map((d) => [d, level])) : {},
      ...(restricted && level
        ? { restricted: Object.fromEntries(this.datasets.map((d) => [d, { graphs: true }])) }
        : {}),
      canMintTokens: false,
      logout: true,
    };
  }

  /** Give one waiting answer, counted from the newest, or refuse it with a status. */
  release(back = 0, refusal?: number) {
    if (!this.waiting.length) return;
    const at = this.waiting.length - 1 - (back % this.waiting.length);
    this.waiting.splice(at, 1)[0].answer(refusal);
  }

  releaseAll() {
    this.holding = false;
    for (const w of this.waiting.splice(0)) w.answer();
  }

  /** Answer one read of the caller, counted from the newest. */
  answerRead(back = 0, ok = true) {
    if (!this.heldReads.length) return;
    const at = this.heldReads.length - 1 - (back % this.heldReads.length);
    this.heldReads.splice(at, 1)[0].answer(ok);
  }
}

/** Run every task and effect that needs no further answer from the server. */
export async function settle(server: SimServer) {
  for (let seen = -1; seen !== server.requests;) {
    seen = server.requests;
    for (let i = 0; i < 4; i++) await new Promise((resolve) => setImmediate(resolve));
    flushSync();
  }
}

/** Sign in as the server's caller. A read left by an earlier sequence is void. */
export async function signIn(server: SimServer) {
  void auth.load();
  await settle(server);
  server.answerRead();
  await settle(server);
}

export type SimAction =
  /** The server changes who the caller is, and with `seen` the page reads it at once. */
  | { do: 'caller'; name: 'alice' | 'bob'; grant: Grant; seen: boolean }
  | { do: 'recheck' | 'logout' | 'hold' }
  | { do: 'whoami'; back: number; ok: boolean }
  | { do: 'answer'; back: number; refusal: number | undefined };

const back = gen.frequency([
  [3, gen.constant(0)],
  [1, gen.int(1, 4)],
]);
/** Weighted actions on the caller and on the answers, to add to those of a component. */
export const simActions = (grants: Grant[]) =>
  [
    [
      3,
      gen.record({
        do: gen.constant('caller'),
        name: gen.constantFrom('alice', 'bob'),
        grant: gen.constantFrom(...grants),
        seen: gen.bool(0.7),
      }),
    ],
    [2, gen.record({ do: gen.constant('recheck') })],
    [4, gen.record({ do: gen.constant('whoami'), back, ok: gen.bool(0.9) })],
    [1, gen.record({ do: gen.constant('logout') })],
    [2, gen.record({ do: gen.constant('hold') })],
    [
      5,
      gen.record({
        do: gen.constant('answer'),
        back,
        refusal: gen.frequency<number | undefined>([
          [5, gen.constant(undefined)],
          [1, gen.constantFrom(500, 409)],
        ]),
      }),
    ],
  ] as [number, ReturnType<typeof gen.constant<SimAction>>][];

export async function simulate(server: SimServer, action: SimAction) {
  switch (action.do) {
    case 'caller':
      server.caller = { name: action.name, grant: action.grant };
      if (!action.seen) return;
      // an earlier failed read leaves nothing for a recheck to refresh
      void (auth.error === null ? auth.recheck() : auth.load());
      await settle(server);
      return server.answerRead();
    case 'recheck':
      void auth.recheck();
      return;
    case 'whoami':
      return server.answerRead(action.back, action.ok);
    case 'logout':
      void auth.logout().catch(() => {});
      return;
    case 'hold':
      server.holding = !server.holding;
      return;
    case 'answer':
      return server.release(action.back, action.refusal);
  }
}

// The seed is fixed, so that a run of the suite always draws the same sequences.
// `PBT_SEED` draws others and `PBT_REPLAY` replays one, and both win over it.
export const simOptions = { seed: 20261227, failureDir: 'none', timeout: 60_000 } as const;

export const buttons = (text: string, root: ParentNode = document) =>
  [...root.querySelectorAll('button')].filter((b) => b.textContent?.trim() === text);
export const button = (text: string, root: ParentNode = document) => buttons(text, root)[0];

/** Put `value` in a field as typing does. */
export function type(field: HTMLInputElement | null | undefined, value: string) {
  if (!field) return;
  field.value = value;
  field.dispatchEvent(new Event('input', { bubbles: true }));
}

/** Choose an option of a menu by its place, as a user does. */
export function choose(select: HTMLSelectElement | null | undefined, nth: number) {
  if (!select || select.disabled || !select.options.length) return;
  select.selectedIndex = nth % select.options.length;
  // Svelte reads the choice with `:checked`, which happy-dom matches on no option
  const chosen = select.options[select.selectedIndex];
  select.querySelector = ((query: string) =>
    query === ':checked'
      ? chosen
      : HTMLElement.prototype.querySelector.call(select, query)) as typeof select.querySelector;
  select.dispatchEvent(new Event('change', { bubbles: true }));
}
