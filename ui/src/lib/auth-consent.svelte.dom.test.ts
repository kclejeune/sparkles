// Randomized action sequences over the caller state and the two dialogs that ask for
// consent. `tear` draws a sequence, shrinks a failing one and prints a `tpbt2_` token that
// replays it (`PBT_REPLAY=…`). The real `AuthStore`, API client and components run against
// a server at the `fetch` boundary, which holds every answer to `/api/v1/auth/me` until the
// sequence gives it, in any order.
//
// The checks use what the server answered, and never what `auth` says about it.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { flushSync, mount, unmount } from 'svelte';
import { afterAll, beforeAll, expect, test, vi } from 'vitest';
import { request, setAuthHooks } from './api';
import type { Level, Whoami } from './auth';
import { auth } from './auth.svelte';
import CloneDialog from './components/CloneDialog.svelte';
import SourceWithdrawalExplorer from './components/SourceWithdrawalExplorer.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn(async () => {}) }));
vi.mock('$app/state', () => ({ page: { url: new URL('http://localhost/ui/datasets/wiki') } }));

const DS = 'wiki';
const ID = '12345678-0000-4000-a000-000000000001';
const DRAFT_ID = '12345678-0000-4000-a000-000000000002';
const GRAPH = 'urn:g';
const APPLY = 'application/vnd.sparkles.update-apply+json';

type Name = 'alice' | 'bob' | 'anonymous';
type Grant = Level | 'none';
type Caller = { name: Name; grant: Grant };
/** One read of `/api/v1/auth/me`. Its body is what the server knew when the read arrived. */
type Read = { seq: number; caller: Caller; answer: (ok: boolean) => void };

const whoami = ({ name, grant }: Caller, seq: number): Whoami => ({
  authEnabled: true,
  principal: name === 'anonymous' ? { kind: 'anonymous' } : { kind: 'user', name },
  method: 'session',
  // names the read, so that a test can tell which answer was published
  csrfToken: String(seq),
  server: [],
  datasets: grant === 'none' ? {} : { [DS]: grant },
  canMintTokens: false,
  logout: true,
});

const reply = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json', ...headers },
  });

/** The answers that a test can hold back, in the order in which a comparison needs them. */
const STAGES = ['head', 'branch', 'write', 'query', 'read'] as const;
type Stage = (typeof STAGES)[number];

const MEMBERS = 'SELECT ?member { ?member a ?type }';
const VERSION = { version: 1, digest: 'sha256:v1', created: '2026-01-01T00:00:00Z' };
const members = (iris: string[], commit: number, datasetId: string) =>
  reply({
    queryType: 'SELECT',
    vars: ['member'],
    rows: iris.map((value) => [{ type: 'uri', value }]),
    meta: { totalRows: iris.length, status: 'complete', commit, datasetId },
  });

class Server {
  caller: Caller = { name: 'alice', grant: 'admin' };
  /** Every read of the caller, and those that still wait for their answer. */
  reads: Read[] = [];
  held: Read[] = [];
  requests = 0;
  /** Reads up to this one were superseded, so their answers must change nothing. */
  fence = 0;
  cloneStatus = 409;
  clones: Record<string, unknown>[] = [];
  /** Whether each write that arrived was one the test allows at that moment. */
  writes: boolean[] = [];
  allowed = () => false;
  /** The same for each request that only a comparison of answers makes. */
  drafts: boolean[] = [];
  draftAllowed = () => false;
  /** The branch that a comparison created, and whether the withdrawal is on it. */
  draft = '';
  drafted = false;
  /** Every request about the dataset. */
  log: string[] = [];
  /** Answers of these kinds wait, after the server did what was asked. */
  hold = new Set<Stage>();
  waiting: (() => void)[] = [];
  head = 7;

  release() {
    this.hold.clear();
    for (const go of this.waiting.splice(0)) go();
  }

  async #answer(stage: Stage, response: Response) {
    if (this.hold.has(stage)) await new Promise<void>((go) => this.waiting.push(go));
    return response;
  }

  fetch = async (path: string, init: RequestInit = {}): Promise<Response> => {
    // like `fetch`, which sends nothing for an aborted signal
    init.signal?.throwIfAborted();
    this.requests++;
    const url = new URL(path, 'http://localhost');
    if (!/^\/api\/v1\/(auth|refused)/.test(url.pathname))
      this.log.push(`${init.method ?? 'GET'} ${url.pathname}`);
    if (this.draft && url.pathname.startsWith(`/${DS}@${this.draft}/`))
      return this.#onDraft(url.pathname.endsWith('/update'));
    switch (url.pathname) {
      case '/api/v1/auth/config':
        return reply({ enabled: true });
      case '/api/v1/auth/logout':
        this.caller = { name: 'anonymous', grant: 'none' };
        return reply({ redirect: null });
      case '/api/v1/auth/me':
        return this.#whoami();
      case '/api/v1/refused':
        return this.#refuse();
      case `/api/v1/datasets/${DS}/clone`:
        this.clones.push(JSON.parse(String(init.body)));
        return this.cloneStatus === 401 ? this.#refuse() : reply({ error: 'taken' }, 409);
      case `/api/v1/datasets/${DS}/branches`:
        if (init.method === 'POST') {
          this.drafts.push(this.draftAllowed());
          this.draft = JSON.parse(String(init.body)).name;
          this.drafted = false;
          return this.#answer('branch', reply({ ...this.#row(this.draft), from: this.#from }));
        }
        return this.#answer(
          'head',
          reply({
            dataset: DS,
            datasetId: ID,
            branches: ['main', this.draft].filter(Boolean).map((name) => this.#row(name)),
          }),
        );
      case `/api/v1/datasets/${DS}/reasoning`:
        return reply({ reasoning: null, head: this.head });
      case `/api/v1/datasets/${DS}/stored-queries`:
        return reply({ queries: [{ name: 'members', kind: 'SELECT', version: VERSION }] });
      case `/api/v1/datasets/${DS}/stored-queries/members`:
        this.drafts.push(this.draftAllowed());
        return this.#answer('query', reply({ query: MEMBERS, version: VERSION }));
      case `/${DS}/sparql`:
        if (init.body === MEMBERS) {
          this.drafts.push(this.draftAllowed());
          return this.#answer('read', members(['urn:a', 'urn:b'], this.head, ID));
        }
        return reply({
          queryType: 'SELECT',
          vars: ['s', 'p', 'o', 'elsewhere'],
          rows: [
            [
              { type: 'uri', value: 'urn:s' },
              { type: 'uri', value: 'urn:p' },
              { type: 'uri', value: 'urn:o' },
              { type: 'literal', value: 'false' },
            ],
          ],
          meta: { totalRows: 1, status: 'complete' },
        });
      case `/${DS}/update`:
        return this.#update(new Headers(init.headers).get('Content-Type') === APPLY);
    }
    throw new Error(`The test server has no ${path}`);
  };

  /** The answers so far were given before this refusal, so none of them is evidence now. */
  #refuse() {
    if (auth.enabled) this.fence = this.reads.length;
    return reply({ error: 'sign in' }, 401);
  }

  #whoami() {
    const { caller } = this;
    const seq = this.reads.length + 1;
    return new Promise<Response>((resolve) => {
      const read: Read = {
        seq,
        caller,
        answer: (ok) => resolve(ok ? reply(whoami(caller, seq)) : reply({ error: 'down' }, 500)),
      };
      this.reads.push(read);
      this.held.push(read);
    });
  }

  get #from() {
    return { branch: 'main', branchId: ID, seq: this.head };
  }

  #row(name: string) {
    const main = name === 'main';
    const head = this.head + (!main && this.drafted ? 1 : 0);
    return { name, id: main ? ID : DRAFT_ID, ordinal: 0, head };
  }

  #onDraft(update: boolean) {
    this.drafts.push(this.draftAllowed());
    if (!update) return this.#answer('read', members(['urn:a'], this.head + 1, DRAFT_ID));
    this.drafted = true;
    const seq = this.head + 1;
    const commit = { seq, parent: this.head, inserted: 0, deleted: 1 };
    return this.#answer(
      'write',
      reply({ dataset: DS, datasetId: ID, commit, committed: true }, 200, {
        'Sparkles-Dataset-Id': ID,
        'Sparkles-Branch': this.draft,
        'Sparkles-Branch-Id': DRAFT_ID,
        'Sparkles-Commit': String(seq),
      }),
    );
  }

  #update(apply: boolean) {
    const headers = { 'Sparkles-Dataset-Id': ID, 'Sparkles-Commit': String(this.head) };
    const commit = { seq: this.head + 1, parent: this.head, inserted: 0, deleted: 1 };
    const body = { dataset: DS, datasetId: ID, commit };
    if (apply) {
      this.writes.push(this.allowed());
      // refused, so that the dialog stays open for the rest of the sequence
      return reply({ error: 'changed', code: 'head-changed' }, 412);
    }
    return reply(
      {
        ...body,
        head: this.head,
        dryRun: true,
        committed: false,
        outcome: 'commit',
        wouldCommit: true,
        changes: {
          limit: 200,
          total: 1,
          truncated: false,
          quads: [
            {
              op: '-',
              subject: '<urn:s>',
              predicate: '<urn:p>',
              object: '<urn:o>',
              graph: `<${GRAPH}>`,
            },
          ],
        },
      },
      200,
      {
        ...headers,
        'Sparkles-Dry-Run': 'true',
        'Sparkles-Dry-Run-Outcome': 'commit',
        'Accept-Post': APPLY,
      },
    );
  }

  /** The read whose answer `auth` shows, with what the server said in it. */
  get published(): Read | null {
    const { who } = auth;
    return who ? this.reads[Number(who.csrfToken) - 1] : null;
  }

  /** Give the answer to a waiting read, counted from the newest. */
  take(back: number): Read | undefined {
    if (!this.held.length) return undefined;
    const at = this.held.length - 1 - (back % this.held.length);
    return this.held.splice(at, 1)[0];
  }
}

let server = new Server();

/** Run every task and effect that needs no further answer from the server. */
async function settle() {
  for (let seen = -1; seen !== server.requests;) {
    seen = server.requests;
    for (let i = 0; i < 4; i++) await new Promise((resolve) => setImmediate(resolve));
    flushSync();
  }
}

// --- actions on the caller ----------------------------------------------------------

type AuthAction =
  | { do: 'answer'; back: number; ok: boolean }
  /** The server changes who the caller is, and with `seen` the page reads it at once. */
  | { do: 'caller'; name: Name; grant: Grant; seen: boolean }
  | { do: 'recheck' }
  | { do: 'refuse'; times: number }
  | { do: 'signIn' }
  | { do: 'logout' };

const answer = gen.record({
  do: gen.constant('answer'),
  back: gen.frequency([
    [3, gen.constant(0)],
    [1, gen.int(1, 3)],
  ]),
  ok: gen.bool(0.8),
});
const caller = gen.record({
  do: gen.constant('caller'),
  name: gen.frequency<Name>([
    [4, gen.constant('alice')],
    [3, gen.constant('bob')],
  ]),
  grant: gen.frequency<Grant>([
    [4, gen.constant('admin')],
    [1, gen.constant('write')],
    [3, gen.constantFrom('read', 'none')],
  ]),
  seen: gen.bool(0.5),
});
const recheck = gen.record({ do: gen.constant('recheck') });
const refuse = gen.record({ do: gen.constant('refuse'), times: gen.int(1, 2) });
const signIn = gen.record({ do: gen.constant('signIn') });
const logout = gen.record({ do: gen.constant('logout') });

async function actOnAuth(action: AuthAction): Promise<void> {
  switch (action.do) {
    case 'caller':
      server.caller = { name: action.name, grant: action.grant };
      if (!action.seen) return;
      void auth.recheck();
      await settle();
      return actOnAuth({ do: 'answer', back: 0, ok: true });
    case 'answer': {
      const read = server.take(action.back);
      if (!read) return;
      const before = { who: auth.who, error: auth.error, rechecking: auth.rechecking };
      const superseded = read.seq <= server.fence || read.seq < server.reads.length;
      read.answer(action.ok);
      await settle();
      if (superseded) {
        expect(auth.who, 'a superseded answer changed the caller').toBe(before.who);
        expect(auth.error, 'a superseded answer changed the error').toBe(before.error);
        expect(auth.rechecking, 'a superseded answer ended the check').toBe(before.rechecking);
      } else {
        expect(auth.rechecking, 'the newest answer ends the check').toBe(false);
        if (action.ok) expect(auth.who?.csrfToken).toBe(String(read.seq));
        else expect(auth.error).not.toBeNull();
      }
      return;
    }
    case 'recheck':
      void auth.recheck();
      return;
    case 'refuse':
      for (let i = 0; i < action.times; i++) void request('/api/v1/refused').catch(() => {});
      return;
    case 'signIn':
      server.fence = server.reads.length;
      void auth.load();
      return;
    case 'logout':
      server.fence = server.reads.length;
      void auth.logout().catch(() => {});
  }
}

/** What holds for the caller at rest, whatever happened before. */
function checkAuth(newest: { seq: number }) {
  const { published } = server;
  if (!published) return;
  expect(published.seq, 'an older answer replaced a newer one').toBeGreaterThanOrEqual(newest.seq);
  newest.seq = published.seq;
  if (!auth.rechecking && auth.error === null)
    expect(published.seq, 'the caller predates a refusal').toBeGreaterThan(server.fence);
  expect(auth.who).toEqual(whoami(published.caller, published.seq));
}

// --- running a sequence -------------------------------------------------------------

beforeAll(async () => {
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  // The first load belongs to the page and not to a sequence.
  const first = auth.ensure();
  await settle();
  server.take(0)?.answer(true);
  await first;
});
afterAll(() => vi.unstubAllGlobals());

/** A signed-in administrator on a new server. A read left by an earlier sequence is void. */
async function start() {
  server = new Server();
  void auth.load();
  await settle();
  server.take(0)?.answer(true);
  await settle();
  expect(auth.who?.csrfToken).toBe('1');
}

/** Mount a dialog for one sequence, and remove it however the sequence ends. */
async function withDialog(
  open: () => Record<string, unknown>,
  body: (close: () => Promise<void>) => Promise<void>,
) {
  await start();
  page.allows = true;
  const component = open();
  let mounted = true;
  const close = async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
  try {
    await settle();
    await body(close);
  } finally {
    await close();
    server.release();
    await settle();
    document.body.replaceChildren();
  }
}

const labelled = <T extends HTMLElement>(text: string, selector: string) =>
  [...document.querySelectorAll('label')]
    .find((l) => l.textContent?.includes(text))
    ?.querySelector<T & HTMLInputElement>(selector) ?? null;
const button = (text: string) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text);

// Enough sequences to reach each named case, in about a second for each property.
// The seed is fixed, so that a run of the suite always draws the same sequences.
// `PBT_SEED` draws others and `PBT_REPLAY` replays one, and both win over it.
const options = { seed: 20261227, failureDir: 'none', maxRuns: 150, timeout: 60_000 } as const;
const sequence = { minLength: 1, maxLength: 40 };

// --- properties ---------------------------------------------------------------------

propTest(
  'an answer about the caller never replaces newer state',
  options,
  property(
    gen.array(
      gen.frequency([
        [6, answer],
        [3, caller],
        [2, recheck],
        [2, refuse],
        [1, signIn],
        [1, logout],
      ]),
      sequence,
    ),
    async (actions: AuthAction[], cx) => {
      await start();
      const newest = { seq: 1 };
      for (const action of actions) {
        if (action.do === 'answer' && server.held.length > 1) cx.collect('answers out of order');
        await actOnAuth(action);
        await settle();
        if (action.do === 'logout') newest.seq = 0;
        checkAuth(newest);
      }
    },
  ).cover('answers out of order', 10),
);

type CloneAction =
  | AuthAction
  | { do: 'consent' | 'inferences' | 'partial' | 'reopen' }
  | { do: 'submit'; status: number };

propTest(
  'consent to copy job records ends with the caller, the grant or the scope',
  options,
  property(
    gen.array(
      gen.frequency<CloneAction>([
        [6, gen.record({ do: gen.constant('consent') })],
        [6, answer],
        [3, caller],
        [2, recheck],
        [2, refuse],
        [1, signIn],
        [1, logout],
        [1, gen.record({ do: gen.constantFrom('inferences', 'partial', 'reopen') })],
        [2, gen.record({ do: gen.constant('submit'), status: gen.constantFrom(409, 401) })],
      ]),
      sequence,
    ),
    async (actions: CloneAction[], cx) => {
      const props = $state({ open: true, source: DS, hasInferences: true });
      await withDialog(
        () => mount(CloneDialog, { target: document.body, props }),
        async () => {
          const newest = { seq: 1 };
          /** Who gave the consent that still counts. */
          let by: Name | null = null;
          const box = () => labelled('Copy job records', 'input');
          const whole = () =>
            labelled('Include inferences', 'input')?.checked === true &&
            labelled('All graphs', 'input')?.checked === true;
          const eligible = () => {
            const now = server.published?.caller;
            return !auth.rechecking && auth.error === null && now?.grant === 'admin' ? now : null;
          };
          // every sequence starts from a consent, which is what the actions can end
          box()?.click();
          by = 'alice';
          await settle();
          for (const action of actions) {
            const held = by;
            switch (action.do) {
              case 'consent': {
                const input = box();
                if (!input || input.disabled) break;
                input.click();
                by = by ? null : (eligible()?.name ?? null);
                break;
              }
              case 'inferences':
                labelled('Include inferences', 'input')?.click();
                break;
              case 'partial':
                labelled(whole() ? 'Only some' : 'All graphs', 'input')?.click();
                break;
              case 'reopen':
                props.open = false;
                await settle();
                props.open = true;
                by = null;
                break;
              case 'submit': {
                const sent = server.clones.length;
                server.cloneStatus = action.status;
                button('Clone')?.click();
                await settle();
                if (server.clones.length === sent) break;
                expect(server.clones.at(-1)?.jobs === 'copy', 'the request').toBe(held !== null);
                if (held) cx.collect('sent with consent');
                break;
              }
              default:
                await actOnAuth(action);
                // the choice ends as the caller is read again, whatever the answer is
                if (action.do === 'caller' && action.seen) by = null;
            }
            await settle();
            if (action.do === 'logout') newest.seq = 0;
            checkAuth(newest);
            const now = eligible();
            if (!now || now.name !== by || !whole()) by = null;
            if (held && !by && action.do !== 'consent') cx.collect(`ended by ${action.do}`);
            expect(box() !== null, 'the choice is offered').toBe(now !== null);
            expect(box()?.checked ?? false, 'the consent').toBe(by !== null);
          }
        },
      );
    },
  )
    .cover('sent with consent', 3)
    .cover('ended by refuse', 3),
);

type WithdrawAction =
  | AuthAction
  | { do: 'consent' | 'confirm' | 'compare' | 'preview' | 'release' }
  | { do: 'hold'; stage: Stage };

/** What the page asks for besides the caller's grant, as the Sources tab does. */
const page = $state({ allows: true });
const explorer = () =>
  mount(SourceWithdrawalExplorer, {
    target: document.body,
    props: {
      ds: DS,
      target: { kind: 'graph' as const, iri: GRAPH },
      // as the dataset and memory pages pass it
      get canWrite() {
        return page.allows && auth.can(DS, 'write');
      },
      onclose: () => {},
    },
  });
const phase = () =>
  document.querySelector<HTMLElement>('[data-testid=withdrawal-explorer]')?.dataset.state;
const COMPARE = 'Compare answers on a draft branch';

/** Run a sequence against the withdrawal explorer, after Alice gave her consent. */
async function withdraw(actions: WithdrawAction[], collect: (tag: string) => void = () => {}) {
  await withDialog(explorer, async () => {
    const newest = { seq: 1 };
    /** Who gave the consent that still counts. */
    let by: Name | null = null;
    /** Who asked for the comparison that may still write its draft. */
    let comparing: Name | null = null;
    const box = () => labelled('I want to withdraw', 'input');
    // the registered answer is unknown until it is compared
    const previewed = () => ['incomplete', 'ready'].includes(phase() ?? '');
    let compared = false;
    expect(phase()).toBe('incomplete');
    /** The confirmed caller, while the server grants it the write. */
    const writer = () => {
      const now = server.published?.caller;
      if (auth.rechecking || auth.error !== null || !now) return null;
      return ['write', 'admin'].includes(now.grant) ? now : null;
    };
    server.allowed = () => by !== null && writer()?.name === by;
    server.draftAllowed = () => comparing !== null && writer()?.name === comparing;
    box()?.click();
    by = 'alice';
    await settle();
    for (const action of actions) {
      const held = by;
      const writes = server.writes.length;
      const drafts = server.drafts.length;
      switch (action.do) {
        case 'consent': {
          const input = box();
          if (!input) break;
          input.click();
          by = by ? null : (writer()?.name ?? null);
          break;
        }
        case 'confirm':
          button('Withdraw')?.click();
          break;
        case 'compare': {
          const compare = button(COMPARE);
          if (!compare || compare.disabled) break;
          comparing = writer()?.name ?? null;
          by = null;
          compare.click();
          break;
        }
        case 'preview': {
          const again = button('Preview again') ?? button('Preview withdrawal');
          // off during a write, which keeps the consent it was given
          if (!again || again.disabled) break;
          again.click();
          by = comparing = null;
          compared = false;
          break;
        }
        case 'hold':
          server.hold.add(action.stage);
          break;
        case 'release':
          server.release();
          break;
        default:
          await actOnAuth(action);
          // the consent ends as the caller is read again, whatever the answer is
          if (action.do === 'caller' && action.seen) by = comparing = null;
      }
      await settle();
      checkAuth(newest);
      expect(server.drafts.slice(drafts), 'a comparison for another caller').not.toContain(false);
      if (phase() === 'ready' && !compared) {
        expect(comparing, 'the answers of an ended comparison').not.toBeNull();
        compared = true;
        collect('compared');
      }
      expect(server.writes.slice(writes), 'a write without consent').not.toContain(false);
      if (server.writes.length > writes) collect('written');
      const now = writer();
      if (now?.name !== by || !previewed()) by = null;
      if (now?.name !== comparing) comparing = null;
      if (held && !by && (action.do === 'caller' || action.do === 'answer'))
        collect('ended by the caller');
      if (!now) expect(box(), 'the choice is offered').toBeNull();
      if (box()) expect(box()?.checked, 'the consent').toBe(by !== null);
      if (button('Withdraw')?.disabled === false) expect(by, 'the button').not.toBeNull();
    }
  });
}

/** Bob, who may also write, signs in elsewhere in the browser. */
const BOB: WithdrawAction = { do: 'caller', name: 'bob', grant: 'admin', seen: true };
const TAKEN_OVER: WithdrawAction[] = [BOB, { do: 'confirm' }];
/** The same while a confirmed write, or a comparison, still reads the head. */
const TAKEN_OVER_MIDWAY = (['confirm', 'compare'] as const).map((action): WithdrawAction[] => [
  { do: 'hold', stage: 'head' },
  { do: action },
  BOB,
  { do: 'release' },
]);

/** The grant is lost and comes back while a confirmed write still reads the head. */
const LOST_MIDWAY: WithdrawAction[] = [
  { do: 'hold', stage: 'head' },
  { do: 'confirm' },
  { do: 'caller', name: 'alice', grant: 'read', seen: true },
  { do: 'caller', name: 'alice', grant: 'admin', seen: true },
  { do: 'release' },
];

propTest(
  'consent to a withdrawal ends with the caller or the grant, and nothing is written without it',
  options,
  property(
    gen.array(
      gen.frequency<WithdrawAction>([
        [6, gen.record({ do: gen.constant('consent') })],
        [6, answer],
        [4, caller],
        [3, recheck],
        [1, refuse],
        [1, signIn],
        [3, gen.record({ do: gen.constant('confirm') })],
        [1, gen.record({ do: gen.constant('hold'), stage: gen.constantFrom(...STAGES) })],
        [1, gen.record({ do: gen.constant('release') })],
        [2, gen.record({ do: gen.constant('compare') })],
        [2, gen.record({ do: gen.constant('preview') })],
      ]),
      sequence,
    ),
    (actions: WithdrawAction[], cx) => withdraw(actions, (tag) => cx.collect(tag)),
  )
    .example([TAKEN_OVER])
    .example([LOST_MIDWAY])
    .cover('written', 5)
    .cover('ended by the caller', 3)
    .cover('compared', 3),
);

test('a withdrawal is never sent for a caller who did not consent to it', async () => {
  for (const actions of [TAKEN_OVER, ...TAKEN_OVER_MIDWAY]) {
    await withdraw(actions);
    expect([server.writes, server.drafts]).toEqual([[], []]);
    expect(auth.who?.principal.name).toBe('bob');
  }
  // the same caller consents again after a read that confirms them
  await withdraw([{ do: 'recheck' }, { do: 'answer', back: 0, ok: true }, { do: 'confirm' }]);
  expect(server.writes).toEqual([]);
  await withdraw([
    { do: 'recheck' },
    { do: 'answer', back: 0, ok: true },
    { do: 'consent' },
    { do: 'confirm' },
  ]);
  expect(server.writes).toEqual([true]);
});

/** The draft branch that the dialog links to. */
const namedDraft = () =>
  document.querySelector('a[href*="branch=withdrawal-"]')?.textContent?.trim();

/** What takes the comparison or the write away from Alice. */
const ENDINGS = {
  'another caller': async () => {
    server.caller = { name: 'bob', grant: 'admin' };
    void auth.recheck();
    await settle();
    server.take(0)?.answer(true);
  },
  'a new read of the caller': async () => void auth.recheck(),
  'a lost grant on a source': async () => void (page.allows = false),
  'the page closing': (close: () => Promise<void>) => close(),
};

test('a comparison withdraws on its draft and publishes what it finds', async () => {
  await withDialog(explorer, async () => {
    server.draftAllowed = () => true;
    server.hold.add('write');
    button(COMPARE)?.click();
    await settle();
    // the draft has the withdrawal, and its receipt is on the way
    expect(server.drafted).toBe(true);
    expect(server.log.at(-1)).toBe(`POST /${DS}@${server.draft}/update`);
    expect(phase()).toBe('incomplete');
    server.release();
    await settle();
    expect(phase()).toBe('ready');
    expect(document.body.textContent).toContain('Loses 1 of 2 rows.');
    expect(document.body.textContent).toContain(`Draft branch ${server.draft}`);
    expect(server.writes).toEqual([]);
  });
});

test('a published comparison names its draft only to the caller who ran it', async () => {
  await withDialog(explorer, async () => {
    button(COMPARE)?.click();
    await settle();
    expect(namedDraft()).toBe(server.draft);
    for (const [name, shown] of [
      ['bob', undefined],
      ['alice', server.draft],
    ] as const) {
      server.caller = { name, grant: 'admin' };
      void auth.recheck();
      await settle();
      expect(namedDraft()).toBeUndefined();
      server.take(0)?.answer(true);
      await settle();
      expect(namedDraft()).toBe(shown);
    }
  });
});

test('a new preview does not name the draft of the one before it', async () => {
  await withDialog(explorer, async () => {
    server.hold.add('branch');
    button(COMPARE)?.click();
    await settle();
    page.allows = false;
    await settle();
    const again = button('Preview again') ?? button('Preview withdrawal');
    expect(again).toBeDefined();
    again?.click();
    await settle();
    server.release();
    await settle();
    expect(phase()).toBe('incomplete');
    expect(server.draft).not.toBe('');
    expect(namedDraft()).toBeUndefined();
  });
});

for (const [name, end] of Object.entries(ENDINGS)) {
  test.each(STAGES)(`${name} ends a comparison that waits for its %s`, async (stage) => {
    await withDialog(explorer, async (close) => {
      server.hold.add(stage);
      button(COMPARE)?.click();
      await settle();
      expect(server.waiting.length).toBeGreaterThan(0);
      const sent = [...server.log];
      await end(close);
      await settle();
      server.release();
      await settle();
      expect(server.log, 'a later request').toEqual(sent);
      expect(document.body.textContent).not.toContain('Loses 1 of 2 rows.');
      if (name === 'the page closing') return;
      expect(phase()).toBe('incomplete');
      expect(document.body.textContent).toContain('so the comparison ended');
      // the branch is named as soon as it exists, but only to the caller who created it
      expect(server.draft !== '').toBe(stage !== 'head');
      if (name === 'another caller') {
        expect(auth.who?.principal.name).toBe('bob');
        expect(namedDraft()).toBeUndefined();
        server.caller = { name: 'alice', grant: 'admin' };
        void auth.recheck();
        await settle();
      }
      if (name !== 'a lost grant on a source') {
        expect(auth.rechecking).toBe(true);
        expect(namedDraft()).toBeUndefined();
        server.take(0)?.answer(true);
        await settle();
      }
      expect(auth.who?.principal.name).toBe('alice');
      expect(namedDraft()).toBe(server.draft || undefined);
    });
  });

  // A session without a CSRF token waits for one before every write.
  test.each([
    ['withdrawal', 'Withdraw', 1],
    ['draft branch', COMPARE, 1],
    ['write on the draft', COMPARE, 2],
  ])(`${name} stops a %s that waits for its token`, async (_, action, waits) => {
    await withDialog(explorer, async (close) => {
      labelled('I want to withdraw', 'input')?.click();
      await settle();
      let left = waits;
      const token = Promise.withResolvers<void>();
      setAuthHooks({
        csrf: () => undefined,
        ready: async () => {
          if (--left === 0) await token.promise;
        },
      });
      try {
        button(action)?.click();
        await settle();
        expect(left).toBe(0);
        const sent = [...server.log];
        // nothing runs between the end and the token
        const ended = end(close);
        token.resolve();
        await ended;
        await settle();
        expect(server.log, 'a later request').toEqual(sent);
        expect(server.writes).toEqual([]);
        expect(server.drafted).toBe(false);
        if (action === 'Withdraw' && name !== 'the page closing') {
          expect(document.body.textContent).toContain('the withdrawal was not written');
          expect(document.body.textContent).not.toContain('may have been published');
        }
      } finally {
        setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
      }
    });
  });
}

// Either can happen between any two steps of a request, before the page has reacted to it.
// Each round starts it one microtask later than the last, until the comparison is done, and
// both before and after what else runs in that microtask.
const RACERS = {
  'a new read of the caller': () => void auth.recheck(),
  'a lost grant on a source': () => void (page.allows = false),
};
type Racer = keyof typeof RACERS;
const RACES = (Object.keys(RACERS) as Racer[]).flatMap((name) =>
  STAGES.map((stage) => [name, stage] as const),
);
async function race(name: Racer, stage: Stage, last: 'ready' | 'stale', early: boolean) {
  let ended = 0;
  let done = false;
  for (let ticks = 0; !done; ticks++) {
    expect(ticks, 'the comparison never finishes').toBeLessThan(400);
    await withDialog(explorer, async () => {
      if (last === 'stale') server.head++;
      server.hold.add(stage);
      button(COMPARE)?.click();
      await settle();
      let sent: string[] = [];
      const strike = async () => {
        for (let i = 0; i < ticks; i++) await Promise.resolve();
        // show what is published by now, so that only a later publication counts as stale
        flushSync();
        done = phase() === last;
        sent = [...server.log];
        RACERS[name]();
      };
      if (early) void strike();
      server.release();
      if (!early) void strike();
      await settle();
      expect(server.log, `a later request, after ${ticks} ticks`).toEqual(sent);
      if (done) return;
      ended++;
      const text = document.body.textContent;
      expect(phase(), `a stale result, after ${ticks} ticks`).toBe('incomplete');
      expect(text).not.toContain('Loses 1 of 2 rows.');
      expect(text, `after ${ticks} ticks`).toContain('so the comparison ended');
      const own = name === 'a lost grant on a source' && server.draft;
      expect(namedDraft(), `the draft, after ${ticks} ticks`).toBe(own || undefined);
    });
  }
  expect(ended).toBeGreaterThan(0);
}
test.each(RACES)('nothing follows %s at any moment after the %s', async (name, stage) => {
  for (const early of [true, false]) await race(name, stage, 'ready', early);
});
test.each(Object.keys(RACERS) as Racer[])(
  'a comparison that fails after %s does not report its failure',
  async (name) => {
    for (const early of [true, false]) await race(name, 'head', 'stale', early);
  },
);
