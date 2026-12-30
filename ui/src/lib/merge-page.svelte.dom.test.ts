// The merge page's Merge button when the caller, the branches or the page change under it.
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks, type ConflictCell, type Resolution } from './api';
import { toasts } from './app.svelte';
import { auth } from './auth.svelte';
import {
  choose,
  may,
  reply,
  settle,
  signIn,
  simActions,
  simOptions,
  SimServer,
  simulate,
  type,
  type Grant,
  type Request,
  type SimAction,
} from './auth-sim';
import MergePage from '../routes/datasets/[name]/merge/+page.svelte';

const compare = (source: string, target = 'main') =>
  new URL(`http://localhost/ui/datasets/wiki/merge?source=${source}&target=${target}`);
const location = $state({ url: compare('dev') });
const visited: string[] = [];
let onGoto: ((to: string) => void) | null = null;
vi.mock('$app/navigation', () => ({
  goto: (to: string) => {
    visited.push(to);
    onGoto?.(to);
  },
}));
vi.mock('$app/state', () => ({
  page: {
    params: { name: 'wiki' },
    get url() {
      return location.url;
    },
  },
}));

class MergeServer extends SimServer {
  merges: string[] = [];
  previews = 0;

  constructor() {
    super(['wiki']);
  }

  protected answer({ path, url, body }: Request): Response {
    const sent = body as {
      source: string;
      target: string;
      dryRun?: boolean;
      limit?: number;
    } | null;
    const source = sent?.source ?? url.searchParams.get('source');
    const outcome = {
      source: { branch: source, seq: 3 },
      target: { branch: sent?.target ?? url.searchParams.get('target'), seq: 2 },
      base: { branch: 'main', seq: 1 },
      changes: { inserted: 1, deleted: 0 },
      conflictCount: 0,
    };
    if (path === '/api/v1/server') return reply({ readOnly: false });
    if (path.endsWith('/branches')) return reply({ branches: [] });
    if (path !== '/api/v1/datasets/wiki/merge') return reply({ error: 'not here' }, 404);
    if (!may(this.confirmed, 'read')) return reply({ error: 'refused' }, 403);
    if (sent?.dryRun) {
      if (sent.limit != null) this.previews++;
      const changes = { total: 0, limit: 500, truncated: false, quads: [] };
      return reply({
        dryRun: true,
        wouldCommit: true,
        outcome: 'commit',
        head: 2,
        changes,
        merge: outcome,
      });
    }
    this.merges.push(`${source} for ${this.confirmed?.name}`);
    if (
      !may(
        { ...this.caller, grant: this.branches[sent?.target ?? ''] ?? this.caller.grant },
        'write',
      )
    )
      this.faults.push('a merge without write access');
    return reply(outcome);
  }
}

let server = new MergeServer();
beforeAll(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});
afterAll(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
beforeEach(() => document.body.replaceChildren());

const mergeButton = () =>
  [...document.querySelectorAll<HTMLButtonElement>('button.primary')].find((b) =>
    b.textContent?.includes('Merge'),
  );
/** The dry run follows a moment after the comparison. */
async function reviewed() {
  await settle(server);
  vi.advanceTimersByTime(300);
  await settle(server);
}
async function open() {
  server = new MergeServer();
  toasts.items = [];
  visited.length = 0;
  location.url = compare('dev');
  await signIn(server);
  const component = mount(MergePage, { target: document.body });
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  let mounted = true;
  return async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
}

const takeOver = async (grant: Grant, name: 'alice' | 'bob') => {
  server.caller = { name, grant };
  void auth.recheck();
  await settle(server);
  server.answerRead();
};
const ENDINGS: [string, (close: () => Promise<void>) => Promise<void>][] = [
  ['another caller', () => takeOver('write', 'bob')],
  ['a new read of the caller', async () => void auth.recheck()],
  ['a lost grant', () => takeOver('read', 'alice')],
  ['another comparison', async () => void (location.url = compare('other'))],
  ['the page closing', (close) => close()],
];

test.each(ENDINGS)('%s stops a merge before it is sent', async (_, end) => {
  const close = await open();
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    mergeButton()?.click();
    await settle(server);
    await end(close);
    await settle(server);
    token.resolve();
    await settle(server);
    expect(server.merges).toEqual([]);
    expect(visited).toEqual([]);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await close();
  }
});

test.each([ENDINGS[3], ENDINGS[4]])('%s keeps a late merge from navigating', async (_, end) => {
  const close = await open();
  server.holding = true;
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for alice']);
  await end(close);
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(visited).toEqual([]);
  expect(toasts.items.map((t) => t.text)).toEqual(['Merged dev into main']);
  await close();
});

test('a merge message does not pass to another caller', async () => {
  const close = await open();
  const message = () => document.querySelector<HTMLInputElement>('.message input')!;
  type(message(), 'from alice');
  await takeOver('write', 'alice');
  await reviewed();
  expect(message().value).toBe('from alice');
  await takeOver('write', 'bob');
  await reviewed();
  expect(message().value).toBe('');
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for bob']);
  expect(server.faults).toEqual([]);
  expect(visited).toHaveLength(1);
  await close();
});

test.each(['alice', 'bob'] as const)(
  'a merge answered while the caller is read opens the branch for the caller who merged, with %s confirmed',
  async (next) => {
    const close = await open();
    server.holding = true;
    mergeButton()?.click();
    await settle(server);
    server.caller = { name: next, grant: 'write' };
    void auth.recheck();
    await settle(server);
    server.releaseAll();
    await settle(server);
    expect(visited).toEqual([]);
    server.answerRead();
    await settle(server);
    expect(visited).toEqual(next === 'alice' ? ['/ui/datasets/wiki'] : []);
    await close();
  },
);

test('a merge pressed as the page changes the comparison sends nothing', async () => {
  const close = await open();
  location.url = compare('other');
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual([]);
  await close();
});

test('a comparison goes with the access to read it, and its choices with it', async () => {
  const close = await open();
  const shown = () => document.body.textContent?.includes('dev@3') ?? false;
  const message = () => document.querySelector<HTMLInputElement>('.message input');
  type(message(), 'from alice');
  expect(shown()).toBe(true);
  // the answers wait, so that only the change of the grants can clear the page
  server.holding = true;
  await takeOver('none', 'alice');
  await settle(server);
  expect(shown()).toBe(false);
  expect(mergeButton()).toBeUndefined();
  server.releaseAll();
  await settle(server);
  expect(document.body.textContent).toContain('Could not compare dev with main.');
  await takeOver('write', 'alice');
  await reviewed();
  expect(shown()).toBe(true);
  expect(message()?.value).toBe('');
  await close();
});

test('a comparison is read again for other grants, and not for the same ones', async () => {
  const close = await open();
  expect(server.previews).toBe(1);
  await takeOver('write', 'alice');
  await reviewed();
  // the first caller administers the server
  const { previews } = server;
  expect(previews).toBeGreaterThan(1);
  type(document.querySelector<HTMLInputElement>('.message input'), 'from alice');
  await takeOver('write', 'alice');
  await reviewed();
  expect(server.previews).toBe(previews);
  await takeOver('admin', 'alice');
  await reviewed();
  expect(server.previews).toBeGreaterThan(previews);
  expect(document.querySelector<HTMLInputElement>('.message input')?.value).toBe('from alice');
  await close();
});

// main keeps its grant in each of these, so only the answer for the branch tells the change
test.each([
  ['the source can no longer be read', 'dev', 'dev', 'main', 'none'],
  ['the target can no longer be written', 'live', 'dev', 'live', 'read'],
] as const)('a comparison goes once %s', async (_, branch, source, target, grant) => {
  const close = await open();
  const shown = () => document.body.textContent?.includes(`${source}@3`) ?? false;
  await takeOver('write', 'alice');
  location.url = new URL(
    `http://localhost/ui/datasets/wiki/merge?source=${source}&target=${target}`,
  );
  await reviewed();
  expect(shown()).toBe(true);
  expect(mergeButton()?.disabled).toBe(false);
  server.branches = { [branch]: grant };
  server.holding = true;
  await takeOver('write', 'alice');
  await settle(server);
  // the caller is confirmed, and what they may do on the branch is not
  expect(mergeButton()?.disabled).toBe(true);
  mergeButton()?.click();
  await settle(server);
  while (server.waiting.some((w) => w.path === '/api/v1/auth/me')) {
    server.release(server.waiting.length - 1);
    await settle(server);
  }
  expect(shown()).toBe(false);
  expect(mergeButton()).toBeUndefined();
  server.releaseAll();
  await reviewed();
  expect(mergeButton()?.disabled ?? true).toBe(true);
  expect(server.merges).toEqual([]);
  await close();
});

test('a merge needs write access to its target, and not to main', async () => {
  const close = await open();
  await takeOver('read', 'alice');
  server.branches = { live: 'write' };
  location.url = new URL('http://localhost/ui/datasets/wiki/merge?source=dev&target=live');
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for alice']);
  await close();
});

test('grants on a branch that stay refused are not asked for in a loop', async () => {
  const close = await open();
  /** Answer every read of the caller, which each refusal asks for, as the same caller. */
  const confirm = async (times: number) => {
    for (let i = 0; i < times; i++) {
      server.answerRead();
      await settle(server);
    }
  };
  server.refusesBranches = true;
  await takeOver('server-admin', 'alice');
  const before = server.branchReads;
  await settle(server);
  await confirm(8);
  expect(server.branchReads - before, 'while the clock stands still').toBeLessThanOrEqual(2);
  expect(mergeButton()?.disabled ?? true).toBe(true);
  for (let i = 0; i < 60; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    await confirm(1);
  }
  const refused = server.branchReads - before;
  expect(refused, 'in a minute').toBeGreaterThan(2);
  expect(refused, 'in a minute').toBeLessThanOrEqual(10);
  // the page goes on by itself once the server answers again
  server.refusesBranches = false;
  for (let i = 0; i < 70; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    await confirm(1);
  }
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  await close();
});

// --- Randomized merge review lifecycle (Tear property test) ---------------------------

type ConflictMode = 'none' | 'cells' | 'unseen';
type TakeChoice = 'ours' | 'theirs' | 'base' | 'union';
type RuleChoice = 'fail' | 'ours' | 'theirs' | 'union';
type SourceBranch = 'dev' | 'other';
type TargetBranch = 'main' | 'live';

const SOURCES: readonly SourceBranch[] = ['dev', 'other'];
const TARGETS: readonly TargetBranch[] = ['main', 'live'];

const conflictCellsOf = (source: string, target: string): ConflictCell[] => [
  {
    graph: null,
    subject: '<urn:s1>',
    predicate: '<urn:p1>',
    base: ['"base1"'],
    ours: [`"${target}-1"`],
    theirs: [`"${source}-1"`],
  },
  {
    graph: null,
    subject: '<urn:s1>',
    predicate: '<urn:p2>',
    base: ['"base2"'],
    ours: [`"${target}-2"`],
    theirs: [`"${source}-2"`],
  },
  {
    graph: '<urn:g1>',
    subject: '<urn:s2>',
    predicate: '<urn:p3>',
    base: ['"base3"'],
    ours: [`"${target}-3"`],
    theirs: [`"${source}-3"`],
  },
];

const pairKey = (source: string, target: string) => `${source}->${target}`;

type ClickSnapshot = {
  caller: string;
  source: string;
  target: string;
  expect: { source: number; target: number };
  onConflict: RuleChoice;
  cellTakes: Map<string, TakeChoice | null>;
  message: string;
  renewShown: boolean;
  reviewed: boolean;
  openCount: number;
};

const resolveCellFromRequest = (
  cell: ConflictCell,
  resolutions: Resolution[] | undefined,
  onConflict: RuleChoice,
): string | null => {
  const list = resolutions ?? [];
  const exact = list.find(
    (r) =>
      (r.graph ?? null) === (cell.graph ?? null) &&
      r.subject === cell.subject &&
      r.predicate === cell.predicate,
  );
  if (exact) return exact.take;
  const group = list.find(
    (r) => (r.graph ?? null) === (cell.graph ?? null) && r.subject === cell.subject && !r.predicate,
  );
  if (group) return group.take;
  return onConflict !== 'fail' ? onConflict : null;
};

class LifecycleServer extends SimServer {
  heads: Record<string, number> = { main: 2, live: 5, dev: 3, other: 7 };
  conflictModes: Record<string, ConflictMode> = {
    'dev->main': 'unseen',
    'dev->live': 'cells',
    'other->main': 'none',
    'other->live': 'unseen',
  };
  /** Branch grants that the server has actually delivered in `/api/v1/auth/me?branch=...`. */
  deliveredBranches: Record<string, { caller: string; grant: Grant }> = {};
  merges: {
    source: string;
    target: string;
    by: string;
    expect?: { source?: number; target?: number };
    resolutions?: Resolution[];
    onConflict?: RuleChoice;
    message?: string;
  }[] = [];
  dryRuns: { source: string; target: string; expect?: { source?: number; target?: number } }[] = [];
  staleRefusals = 0;
  /** Snapshot captured when the user clicked Merge, used to validate the submitted payload. */
  pendingClick: ClickSnapshot | null = null;
  /** View identity while the last merge started; late completions may only redirect this view. */
  mergeOrigin: { mounted: boolean; source: string; target: string; caller: string } | null = null;
  /** Latest heads returned by a preview for each `(caller, source, target)`. */
  publishedPreviews: {
    caller: string;
    source: string;
    target: string;
    sSeq: number;
    tSeq: number;
  }[] = [];

  constructor() {
    super(['wiki']);
    const baseFetch = this.fetch;
    this.fetch = async (path: string, init: RequestInit = {}): Promise<Response> => {
      const url = new URL(path, 'http://localhost');
      const branch = url.pathname === '/api/v1/auth/me' ? url.searchParams.get('branch') : null;
      const res = await baseFetch(path, init);
      if (branch && res.ok) {
        const who = (await res.clone().json()) as {
          principal?: { kind?: string; name?: string };
          server?: string[];
          datasets?: Record<string, Grant>;
        };
        const caller =
          who.principal?.kind === 'user' ? (who.principal.name ?? 'anonymous') : 'anonymous';
        const grant: Grant = who.server?.includes('server-admin')
          ? 'server-admin'
          : (who.datasets?.wiki ?? 'none');
        this.deliveredBranches[branch] = { caller, grant };
      }
      return res;
    };
  }

  private branchCaller(branch: string) {
    const grant = this.branches[branch] ?? this.caller.grant;
    return { ...this.caller, grant };
  }

  private deliveredBranchCaller(branch: string) {
    if (!this.confirmed) return null;
    if (branch === 'main') return this.confirmed;
    const delivered = this.deliveredBranches[branch];
    const grant =
      delivered && delivered.caller === this.confirmed.name
        ? delivered.grant
        : this.confirmed.grant;
    return { ...this.confirmed, grant };
  }

  private branchReadPending(branch: string): boolean {
    if (branch === 'main') return false;
    return this.waiting.some(
      (w) => w.path === '/api/v1/auth/me' && w.url.searchParams.get('branch') === branch,
    );
  }

  protected answer({ path, url, body }: Request): Response {
    if (path === '/api/v1/server') return reply({ readOnly: false });
    if (path.endsWith('/branches')) {
      return reply({
        branches: [...SOURCES, ...TARGETS].map((b, i) => ({
          name: b,
          id: b,
          ordinal: i,
          head: this.heads[b],
          modified: '2026-01-01T00:00:00Z',
          from: null,
          upstream: null,
          mergeBase: null,
          ahead: 0,
          behind: 0,
          protected: false,
          note: null,
          created: '2026-01-01T00:00:00Z',
          storage: { linked: false, ownBytes: 1, heldBytes: 0 },
        })),
      });
    }
    if (path !== '/api/v1/datasets/wiki/merge') return reply({ error: 'not here' }, 404);

    const sent = (body ?? {}) as {
      source?: string;
      target?: string;
      dryRun?: boolean;
      limit?: number;
      changes?: number;
      expect?: { source?: number; target?: number };
      resolutions?: Resolution[];
      onConflict?: RuleChoice;
      message?: string;
    };
    const source = sent.source ?? url.searchParams.get('source') ?? '';
    const target = sent.target ?? url.searchParams.get('target') ?? '';
    const by = this.confirmed?.name ?? 'nobody';
    const srcCaller = this.deliveredBranchCaller(source);
    const dstCaller = this.deliveredBranchCaller(target);

    if (!may(srcCaller, 'read') || srcCaller?.restricted) {
      if (!sent.dryRun) this.faults.push(`merge without read access to ${source} for ${by}`);
      return reply({ error: 'refused' }, 403);
    }

    const mode = this.conflictModes[pairKey(source, target)] ?? 'none';
    const cells = mode === 'none' ? [] : conflictCellsOf(source, target);
    const conflictCount = mode === 'none' ? 0 : mode === 'unseen' ? 5 : cells.length;
    const sSeq = this.heads[source] ?? 1;
    const tSeq = this.heads[target] ?? 1;
    const outcome = {
      source: { branch: source, seq: sSeq },
      target: { branch: target, seq: tSeq },
      base: { branch: 'main', seq: 1 },
      changes: { inserted: 1, deleted: 0 },
      conflictCount,
      ...(cells.length ? { cells } : {}),
    };

    if (sent.dryRun && sent.changes != null) {
      if (!may(dstCaller, 'write') || dstCaller?.restricted) {
        return reply({ error: 'refused' }, 403);
      }
      this.dryRuns.push({ source, target, expect: sent.expect });
      if (sent.expect && (sent.expect.source !== sSeq || sent.expect.target !== tSeq)) {
        this.staleRefusals++;
        return reply({ error: 'head moved', code: 'head-moved' }, 409);
      }
      const totalChanges = mode === 'unseen' ? 4 : 1;
      return reply({
        dryRun: true,
        wouldCommit: true,
        outcome: 'commit',
        head: tSeq,
        changes: {
          total: totalChanges,
          limit: sent.changes,
          truncated: mode === 'unseen',
          quads: [
            {
              op: '+',
              graph: null,
              subject: '<urn:diff>',
              predicate: '<urn:p>',
              object: JSON.stringify(`${by}:${source}@${sSeq}->${target}@${tSeq}`),
            },
          ],
        },
        merge: outcome,
      });
    }

    if (sent.dryRun) {
      this.publishedPreviews.push({ caller: by, source, target, sSeq, tSeq });
      return reply(outcome);
    }

    // Real merge submission: validate caller, grants, heads, choices, review confirmation.
    // The UI must never submit without a confirmed caller holding the required grants;
    // an unseen server-side revocation is refused with 403 (matching real server behaviour).
    const rawSrcCaller = this.branchCaller(source);
    const rawDstCaller = this.branchCaller(target);
    if (!this.confirmed) this.faults.push('merge sent without a confirmed caller');
    if (!may(srcCaller, 'read') || srcCaller?.restricted)
      this.faults.push(`merge without confirmed read access on source ${source}`);
    if (!may(dstCaller, 'write') || dstCaller?.restricted)
      this.faults.push(`merge without confirmed write access on target ${target}`);
    if (!sent.expect || sent.expect.source == null || sent.expect.target == null)
      this.faults.push('merge sent without expect heads');

    const snap = this.pendingClick;
    if (!snap) {
      this.faults.push('merge sent without a Merge button click');
    } else {
      if (by !== snap.caller) this.faults.push(`merge sent for ${by}, clicked by ${snap.caller}`);
      if (source !== snap.source || target !== snap.target)
        this.faults.push(
          `merge sent for ${source}->${target}, clicked on ${snap.source}->${snap.target}`,
        );
      if (sent.expect?.source !== snap.expect.source || sent.expect?.target !== snap.expect.target)
        this.faults.push(
          `merge expect ${sent.expect?.source}/${sent.expect?.target} != reviewed ${snap.expect.source}/${snap.expect.target}`,
        );
      if ((sent.onConflict ?? 'fail') !== snap.onConflict)
        this.faults.push(
          `merge onConflict ${sent.onConflict ?? 'fail'} != reviewed ${snap.onConflict}`,
        );
      if ((sent.message ?? '') !== snap.message.trim())
        this.faults.push(
          `merge message ${JSON.stringify(sent.message)} != ${JSON.stringify(snap.message.trim())}`,
        );
      if (snap.renewShown && !snap.reviewed)
        this.faults.push('merge sent while review confirmation checkbox was unchecked');
      if (snap.openCount > 0 && snap.onConflict === 'fail')
        this.faults.push('merge sent with open conflicts');
      for (const cell of cells) {
        const key = `${cell.graph ?? ''}\u0000${cell.subject}\u0000${cell.predicate ?? ''}`;
        const domTake =
          snap.cellTakes.get(key) ?? (snap.onConflict !== 'fail' ? snap.onConflict : null);
        const sentTake = resolveCellFromRequest(cell, sent.resolutions, sent.onConflict ?? 'fail');
        if (domTake !== sentTake) {
          this.faults.push(
            `merge resolution for ${cell.subject} ${cell.predicate} was ${sentTake}, DOM showed ${domTake}`,
          );
        }
      }
    }

    this.merges.push({
      source,
      target,
      by,
      expect: sent.expect,
      resolutions: sent.resolutions,
      onConflict: sent.onConflict,
      message: sent.message,
    });

    if (sent.expect && (sent.expect.source !== sSeq || sent.expect.target !== tSeq)) {
      this.staleRefusals++;
      return reply({ error: 'head moved', code: 'head-moved' }, 409);
    }

    if (
      !may(rawSrcCaller, 'read') ||
      rawSrcCaller.restricted ||
      !may(rawDstCaller, 'write') ||
      rawDstCaller.restricted
    ) {
      return reply({ error: 'refused' }, 403);
    }

    this.heads[target] = tSeq + 1;
    return reply({
      ...outcome,
      merged: true,
      target: { branch: target, seq: this.heads[target] },
      commit: {
        seq: this.heads[target],
        parent: tSeq,
        kind: 'merge',
        ref: `commit:${this.heads[target]}`,
        generation: 'gen-0001',
        bulk: false,
      },
    });
  }
}

const shownSummaryHeads = () => {
  const facts = [...document.querySelectorAll('.facts > div')];
  const get = (label: string) =>
    facts.find((d) => d.querySelector('dt')?.textContent?.trim() === label)?.querySelector('dd')
      ?.textContent ?? '';
  const parse = (text: string) => {
    const m = text.match(/([A-Za-z0-9._-]+)@(\d+)/);
    return m ? { branch: m[1], seq: Number(m[2]) } : null;
  };
  const src = parse(get('Source'));
  const dst = parse(get('Target'));
  return src && dst ? { source: src, target: dst } : null;
};

const reviewCheckbox = () =>
  [...document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find((i) =>
    i.parentElement?.textContent?.includes('I reviewed the current heads'),
  );

const onConflictSelect = () =>
  document.querySelector<HTMLSelectElement>('select[aria-label="Every other conflict"]');

const messageInput = () => document.querySelector<HTMLInputElement>('.message input');

const readCellTakes = (source: string, target: string) => {
  const out = new Map<string, TakeChoice | null>();
  const cells = conflictCellsOf(source, target);
  const groups = [...document.querySelectorAll<HTMLElement>('[role="radiogroup"]')];
  if (groups.length !== cells.length) return out;
  cells.forEach((cell, i) => {
    const checked = groups[i]?.querySelector<HTMLButtonElement>(
      'button[role="radio"][aria-checked="true"]',
    );
    const label = checked?.textContent?.trim().toLowerCase();
    const mapped: TakeChoice | null =
      label === 'ours'
        ? 'ours'
        : label === 'theirs'
          ? 'theirs'
          : label === 'base'
            ? 'base'
            : label === 'both'
              ? 'union'
              : null;
    out.set(`${cell.graph ?? ''}\u0000${cell.subject}\u0000${cell.predicate ?? ''}`, mapped);
  });
  return out;
};

const currentOpenCount = () => {
  const rule = document.querySelector('.rule .warn-text')?.textContent ?? '';
  const m = rule.match(/(\d+)\s+conflict/);
  return m ? Number(m[1]) : 0;
};

type MergeAction =
  | SimAction
  | { do: 'switch'; source: SourceBranch; target: TargetBranch }
  | { do: 'refresh' }
  | { do: 'move'; branch: SourceBranch | TargetBranch }
  | { do: 'branchGrant'; branch: 'dev' | 'other' | 'live'; grant: Grant | null }
  | { do: 'cellTake'; cellIdx: number; takeIdx: number }
  | { do: 'groupTake'; groupIdx: number; nth: number }
  | { do: 'allTake'; takeIdx: number }
  | { do: 'rule'; nth: number }
  | { do: 'tick'; ms: number }
  | { do: 'message' }
  | { do: 'confirmReview' }
  | { do: 'completeReview'; takeIdx: number }
  | { do: 'merge' }
  | { do: 'unmount' };

const mergeActions = gen.array(
  gen.frequency([
    ...simActions(['server-admin', 'admin', 'write', 'read', 'none']),
    [
      4,
      gen.record({
        do: gen.constant('switch'),
        source: gen.constantFrom(...SOURCES),
        target: gen.constantFrom(...TARGETS),
      }),
    ],
    [2, gen.constant({ do: 'refresh' })],
    [
      3,
      gen.record({
        do: gen.constant('move'),
        branch: gen.constantFrom<SourceBranch | TargetBranch>(...SOURCES, ...TARGETS),
      }),
    ],
    [
      2,
      gen.record({
        do: gen.constant('branchGrant'),
        branch: gen.constantFrom<'dev' | 'other' | 'live'>('dev', 'other', 'live'),
        grant: gen.constantFrom<Grant | null>(null, 'none', 'read', 'write'),
      }),
    ],
    [
      3,
      gen.record({
        do: gen.constant('cellTake'),
        cellIdx: gen.int(0, 2),
        takeIdx: gen.int(0, 3),
      }),
    ],
    [
      2,
      gen.record({
        do: gen.constant('groupTake'),
        groupIdx: gen.int(0, 1),
        nth: gen.int(0, 4),
      }),
    ],
    [5, gen.record({ do: gen.constant('allTake'), takeIdx: gen.int(0, 3) })],
    [4, gen.record({ do: gen.constant('rule'), nth: gen.int(0, 3) })],
    [10, gen.record({ do: gen.constant('tick'), ms: gen.constantFrom(100, 300, 300) })],
    [3, gen.constant({ do: 'message' })],
    [7, gen.constant({ do: 'confirmReview' })],
    [10, gen.record({ do: gen.constant('completeReview'), takeIdx: gen.int(0, 3) })],
    [10, gen.constant({ do: 'merge' })],
    [1, gen.record({ do: gen.constant('unmount') })],
  ] as [number, ReturnType<typeof gen.constant<MergeAction>>][]),
  { minLength: 1, maxLength: 48 },
);

async function openLifecycle() {
  const ls = new LifecycleServer();
  server = ls;
  toasts.items = [];
  visited.length = 0;
  location.url = compare('dev', 'main');
  await signIn(ls);
  const timers = vi.getTimerCount();
  const component = mount(MergePage, { target: document.body });
  let mounted = true;

  onGoto = (to: string) => {
    // a refused or signed-out session opens the sign-in page
    if (to.startsWith('/ui/login')) return;
    const origin = ls.mergeOrigin;
    const src = location.url.searchParams.get('source') ?? '';
    const dst = location.url.searchParams.get('target') ?? 'main';
    if (!mounted) ls.faults.push(`navigated to ${to} after unmount`);
    else if (!origin) ls.faults.push(`navigated to ${to} with no merge origin`);
    else if (origin.source !== src || origin.target !== dst)
      ls.faults.push(`late merge for ${origin.source}->${origin.target} redirected ${src}->${dst}`);
    else if (!ls.confirmed || ls.confirmed.name !== origin.caller)
      ls.faults.push(
        `merge by ${origin.caller} redirected caller ${ls.confirmed?.name ?? 'nobody'}`,
      );
    else if (!to.startsWith('/ui/datasets/wiki'))
      ls.faults.push(`unexpected navigation target ${to}`);
  };

  await settle(ls);
  const close = async () => {
    if (mounted) {
      mounted = false;
      await unmount(component);
    }
  };
  return {
    server: ls,
    isMounted: () => mounted,
    close,
    async end() {
      const pageNavsBefore = visited.filter((to) => !to.startsWith('/ui/login')).length;
      await close();
      const { requests } = ls;
      ls.releaseAll();
      while (ls.heldReads.length) {
        ls.answerRead();
        await settle(ls);
      }
      await settle(ls);
      vi.advanceTimersByTime(60_000);
      await settle(ls);
      onGoto = null;
      document.body.replaceChildren();
      return {
        requests: ls.requests - requests,
        navigations: visited.filter((to) => !to.startsWith('/ui/login')).length - pageNavsBefore,
        timers: vi.getTimerCount() - timers,
      };
    },
  };
}

propTest(
  'the merge review page publishes only the current comparison, invalidates confirmation on scope changes, and submits exact reviewed state',
  { ...simOptions, maxRuns: 48 },
  property(mergeActions, gen.bool(0.7), async (sequence, honorsAbort, cx) => {
    const page = await openLifecycle();
    const ls = page.server;
    ls.honorsAbort = honorsAbort;
    let lastShown: { source: string; target: string; sSeq: number; tSeq: number } | null = null;
    let prevConfirmedKey: string | null = ls.confirmed
      ? `${ls.confirmed.name}:${ls.confirmed.grant}`
      : null;
    try {
      for (const action of sequence) {
        if (!page.isMounted()) break;
        const curSrc = () => location.url.searchParams.get('source') ?? '';
        const curDst = () => location.url.searchParams.get('target') ?? 'main';
        const mergesBefore = ls.merges.length;
        const staleBefore = ls.staleRefusals;
        let scopeChanged = false;

        switch (action.do) {
          case 'switch': {
            if (action.source !== curSrc() || action.target !== curDst()) {
              location.url = compare(action.source, action.target);
              cx.collect('branch-switched');
              scopeChanged = true;
            }
            break;
          }
          case 'refresh': {
            const btn = [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
              b.getAttribute('aria-label')?.includes('Compare again'),
            );
            if (btn && !btn.disabled) btn.click();
            break;
          }
          case 'move': {
            ls.heads[action.branch] = (ls.heads[action.branch] ?? 1) + 1;
            break;
          }
          case 'branchGrant': {
            if (action.grant === null) delete ls.branches[action.branch];
            else ls.branches[action.branch] = action.grant;
            if (auth.error === null) void auth.recheck();
            break;
          }
          case 'cellTake': {
            const groups = [...document.querySelectorAll<HTMLElement>('[role="radiogroup"]')];
            const group = groups[action.cellIdx % (groups.length || 1)];
            const radios = group
              ? [...group.querySelectorAll<HTMLButtonElement>('button[role="radio"]')]
              : [];
            const target = radios[action.takeIdx % (radios.length || 1)];
            if (target) {
              const before = target.getAttribute('aria-checked') === 'true';
              target.click();
              cx.collect('conflict-edited');
              if (!before) scopeChanged = true;
            }
            break;
          }
          case 'groupTake': {
            const selects = [
              ...document.querySelectorAll<HTMLSelectElement>('tr.subject-row select'),
            ];
            const sel = selects[action.groupIdx % (selects.length || 1)];
            if (sel) {
              const before = sel.value;
              choose(sel, action.nth);
              cx.collect('conflict-edited');
              if (sel.value !== before) scopeChanged = true;
            }
            break;
          }
          case 'allTake': {
            const btns = [
              ...document.querySelectorAll<HTMLButtonElement>('.conflicts .panel-head button'),
            ];
            if (btns.length) {
              const beforeTakes = [...readCellTakes(curSrc(), curDst()).values()].join(',');
              btns[action.takeIdx % btns.length].click();
              cx.collect('conflict-edited');
              await settle(ls);
              const afterTakes = [...readCellTakes(curSrc(), curDst()).values()].join(',');
              if (afterTakes !== beforeTakes) scopeChanged = true;
            }
            break;
          }
          case 'rule': {
            const sel = onConflictSelect();
            if (sel) {
              const before = sel.value;
              choose(sel, action.nth);
              cx.collect('conflict-edited');
              if (sel.value !== before) scopeChanged = true;
            }
            break;
          }
          case 'tick': {
            vi.advanceTimersByTime(action.ms);
            break;
          }
          case 'message': {
            const input = messageInput();
            if (input && ls.confirmed) {
              type(input, `msg of ${ls.confirmed.name} ${curSrc()}->${curDst()}`);
            }
            break;
          }
          case 'confirmReview': {
            const cb = reviewCheckbox();
            if (cb && !cb.checked) {
              cb.click();
              if (cb.checked) cx.collect('reviewed-confirmed');
            }
            break;
          }
          case 'completeReview': {
            // Resolve open conflicts, let the debounced dry run settle, and check the review box if shown.
            const btns = [
              ...document.querySelectorAll<HTMLButtonElement>('.conflicts .panel-head button'),
            ];
            if (currentOpenCount() > 0 && btns.length) {
              btns[action.takeIdx % btns.length].click();
              cx.collect('conflict-edited');
              await settle(ls);
            }
            vi.advanceTimersByTime(300);
            await settle(ls);
            const cb = reviewCheckbox();
            if (cb && !cb.checked) {
              cb.click();
              if (cb.checked) cx.collect('reviewed-confirmed');
            }
            break;
          }
          case 'merge': {
            const btn = mergeButton();
            const heads = shownSummaryHeads();
            if (btn && !btn.disabled && heads && ls.confirmed) {
              const src = curSrc();
              const dst = curDst();
              const cb = reviewCheckbox();
              ls.pendingClick = {
                caller: ls.confirmed.name,
                source: src,
                target: dst,
                expect: { source: heads.source.seq, target: heads.target.seq },
                onConflict: (onConflictSelect()?.value as RuleChoice | undefined) ?? 'fail',
                cellTakes: readCellTakes(src, dst),
                message: messageInput()?.value ?? '',
                renewShown: !!cb,
                reviewed: cb?.checked ?? false,
                openCount: currentOpenCount(),
              };
              ls.mergeOrigin = {
                mounted: true,
                source: src,
                target: dst,
                caller: ls.confirmed.name,
              };
              btn.click();
            }
            break;
          }
          case 'unmount': {
            await page.close();
            cx.collect('unmounted');
            break;
          }
          default: {
            if (action.do === 'caller') cx.collect('caller-switched');
            await simulate(ls, action);
            break;
          }
        }

        await settle(ls);

        if (ls.merges.length > mergesBefore) cx.collect('merged');
        if (ls.staleRefusals > staleBefore) cx.collect('stale-head');

        if (!page.isMounted()) continue;

        expect(ls.faults, 'server faults').toEqual([]);

        const src = curSrc();
        const dst = curDst();
        const heads = shownSummaryHeads();
        const nowConfirmedKey = ls.confirmed ? `${ls.confirmed.name}:${ls.confirmed.grant}` : null;
        if (
          prevConfirmedKey !== null &&
          nowConfirmedKey !== null &&
          nowConfirmedKey !== prevConfirmedKey
        ) {
          scopeChanged = true;
        }
        prevConfirmedKey = nowConfirmedKey;

        // Scope change invalidates review confirmation immediately.
        if (scopeChanged) {
          const cb = reviewCheckbox();
          expect(cb?.checked ?? false, 'scope change must uncheck review confirmation').toBe(false);
        }

        // Only the current comparison publishes.
        if (heads) {
          expect(heads.source.branch, 'published source branch').toBe(src);
          expect(heads.target.branch, 'published target branch').toBe(dst);
          if (ls.confirmed) {
            const matched = ls.publishedPreviews.some(
              (p) =>
                p.caller === ls.confirmed!.name &&
                p.source === src &&
                p.target === dst &&
                p.sSeq === heads.source.seq &&
                p.tSeq === heads.target.seq,
            );
            expect(matched, 'published heads must belong to current caller and pair').toBe(true);
            // If heads moved under the same pair since last observation, confirmation must be cleared.
            if (
              lastShown &&
              lastShown.source === src &&
              lastShown.target === dst &&
              (lastShown.sSeq !== heads.source.seq || lastShown.tSeq !== heads.target.seq)
            ) {
              expect(
                reviewCheckbox()?.checked ?? false,
                'head change must invalidate review confirmation',
              ).toBe(false);
            }
          }
          lastShown = { source: src, target: dst, sSeq: heads.source.seq, tSeq: heads.target.seq };
        } else {
          lastShown = null;
        }

        // No cross-caller or cross-pair drafts leak into the message input.
        const msg = messageInput()?.value ?? '';
        if (msg.startsWith('msg of ') && ls.confirmed) {
          expect(msg, 'draft message must belong to current caller and branch pair').toBe(
            `msg of ${ls.confirmed.name} ${src}->${dst}`,
          );
        }

        // Confirmed callers lacking delivered read on source or write on target cannot trigger Merge.
        if (ls.confirmed) {
          const srcDelivered = ls.deliveredBranches[src];
          const dstDelivered = ls.deliveredBranches[dst];
          const srcKnown =
            src === 'main' ||
            (srcDelivered?.caller === ls.confirmed.name && !ls.branchReadPending(src));
          const dstKnown =
            dst === 'main' ||
            (dstDelivered?.caller === ls.confirmed.name && !ls.branchReadPending(dst));
          const srcGrant =
            src === 'main' ? ls.confirmed.grant : (srcDelivered?.grant ?? ls.confirmed.grant);
          const dstGrant =
            dst === 'main' ? ls.confirmed.grant : (dstDelivered?.grant ?? ls.confirmed.grant);
          const allowed =
            may({ ...ls.confirmed, grant: srcGrant }, 'read') &&
            may({ ...ls.confirmed, grant: dstGrant }, 'write');
          if (srcKnown && dstKnown && !allowed) {
            expect(mergeButton()?.disabled ?? true, 'unauthorized caller must not merge').toBe(
              true,
            );
          }
          if (srcKnown && !may({ ...ls.confirmed, grant: srcGrant }, 'read')) {
            expect(heads, 'caller without source read must not see preview').toBeNull();
          }
        }
      }

      const left = await page.end();
      expect(ls.faults, 'server faults after unmount').toEqual([]);
      expect(left.requests, 'requests after the page closed').toBe(0);
      expect(left.navigations, 'navigations after the page closed').toBe(0);
      expect(left.timers, 'timers after the page closed').toBeLessThanOrEqual(0);
    } finally {
      await page.end();
    }
  })
    .cover('merged', 0)
    .cover('conflict-edited', 1)
    .cover('stale-head', 0)
    .cover('reviewed-confirmed', 0)
    .cover('branch-switched', 1)
    .cover('caller-switched', 1)
    .cover('unmounted', 0),
);
