// Interleavings of the release board's reads: a branch or dataset switch, a refresh and the
// comparisons, each against replies that arrive late.
import { describe, expect, it, vi, type Mock } from 'vitest';
import {
  ApiError,
  queryWithReplay,
  type MergeOutcome,
  type SparklesResult,
  type StoredQuery,
  type Term,
} from './api';
import { sha256 } from './sha256';
import { ReleaseBoardState, type BoardDeps } from './release-board.svelte';

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const outcome = (source = 'dev', seq = 7): MergeOutcome => ({
  fastForward: true,
  source: { branch: source, seq },
  target: { branch: 'main', seq: 4 },
  base: { branch: 'main', seq: 4 },
  conflicts: { found: 0, resolved: 0 },
});

const rows = (...values: string[]) =>
  ({
    queryType: 'SELECT',
    vars: ['v'],
    rows: values.map((value) => [{ type: 'uri', value }]),
    meta: { totalRows: values.length, sentRows: values.length },
  }) as unknown as SparklesResult;

const stored = (name: string): StoredQuery => ({
  name,
  kind: 'SELECT',
  mcp: false,
  version: { version: 1, created: '', digest: `d-${name}` },
});

const TEXT = 'SELECT ?v { ?v ?p ?o }';
const suite = { suite: 'urn:s', revision: 'r', state: 'current' };
const iri = (value: string): Term => ({ type: 'uri', value });
const lit = (value: string): Term => ({ type: 'literal', value });
/** A check that pins version 1 of `q` with the digest of `text`. */
const pinned = (text = TEXT) => ({
  suite: iri('urn:s'),
  check: iri('urn:c'),
  type: iri('urn:x-sparkles:checks#QueryCheck'),
  name: lit('q'),
  version: lit('1'),
  digest: lit(`sha256:${sha256(text)}`),
});
/** `select` answering the checks, and nothing for the lock proposals. */
const checks = (...rows: Record<string, Term>[]) =>
  vi.fn(async (_ds: string, sparql: string) => (sparql.includes('storedQueryDigest') ? rows : []));
const passed = (o: MergeOutcome): MergeOutcome => ({
  ...o,
  gate: {
    passed: true,
    source: { branch: 'dev', branchId: 'b', seq: 7 },
    target: { branch: 'main', branchId: 'a', seq: 4 },
    suites: [
      {
        suite: 'urn:s',
        passed: true,
        blocked: [],
        report: { results: [{ check: 'urn:c', status: 'passed', blocks: false }] },
      },
    ],
  },
});

const branch = (name: string, head: number) => ({
  name,
  head,
  id: `id-${name}`,
});

function board(over: { [K in keyof BoardDeps]?: Mock<(...args: never[]) => unknown> } = {}) {
  const deps: Record<keyof BoardDeps, Mock<(...args: never[]) => unknown>> = {
    branches: vi.fn(async () => ({
      dataset: 'ds',
      datasetId: 'x',
      branches: [branch('main', 4), branch('dev', 7), branch('other', 9)],
    })),
    mergePreview: vi.fn(async (_ds: string, source: string) =>
      outcome(source, source === 'dev' ? 7 : 9),
    ),
    catalog: vi.fn(async () => ({ queries: [stored('q')] })),
    definition: vi.fn(async (_ds: string, name: string) => ({ ...stored(name), query: TEXT })),
    requiredSuites: vi.fn(async () => []),
    select: vi.fn(async () => []),
    answer: vi.fn(async (target: string) => (target.includes('@') ? rows('urn:b') : rows('urn:a'))),
    diff: vi.fn(async () => ({ added: 0, removed: 0, quads: [] })),
    ...over,
  };
  return { deps, state: new ReleaseBoardState(deps as unknown as BoardDeps) };
}

const settled = (s: ReleaseBoardState) =>
  vi.waitFor(() => expect(s.waiting === 0 && !s.comparing && s.phase === 'ready').toBe(true));

describe('ReleaseBoardState', () => {
  it('compares the answers at the commits of the preview', async () => {
    const { state, deps } = board();
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0].status).toBe('changed');
    const calls = deps.answer.mock.calls as unknown as [string, unknown, string][];
    expect(calls.slice(0, 2).map((c) => [c[0], c[2]])).toEqual([
      ['ds', 'commit:4'],
      ['ds@dev', 'commit:7'],
    ]);
  });

  it('does not report a query that changes on its own', async () => {
    let n = 0;
    const { state } = board({ answer: vi.fn(async () => rows(`urn:${n++}`)) });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0].status).toBe('unsupported');
  });

  it('drops the preview of the branch before', async () => {
    const late = deferred<MergeOutcome>();
    const { state } = board({
      mergePreview: vi.fn((_ds: string, source: string) =>
        source === 'dev' ? late.promise : Promise.resolve(outcome(source, 9)),
      ),
    });
    const first = state.setContext('ds', 'dev', 'main');
    await state.setContext('ds', 'other', 'main');
    late.resolve(outcome('dev', 7));
    await first;
    expect(state.preview?.source.branch).toBe('other');
    expect(state.phase).toBe('ready');
  });

  it('drops the failure and the answers of the dataset before', async () => {
    const late = deferred<MergeOutcome>();
    const slow = deferred<SparklesResult>();
    const { state } = board({
      mergePreview: vi.fn((ds: string, source: string) =>
        ds === 'old' ? late.promise : Promise.resolve(outcome(source)),
      ),
      answer: vi.fn((target: string) =>
        target.startsWith('ds2') ? slow.promise : Promise.resolve(rows('urn:a')),
      ),
    });
    const first = state.setContext('old', 'dev', 'main');
    await state.setContext('ds2', 'dev', 'main');
    late.reject(new ApiError(403, 'no'));
    await first;
    expect(state.phase).toBe('ready');
    // ds2's comparison is running when the board moves on
    await state.setContext('ds3', 'dev', 'main');
    await settled(state);
    slow.resolve(rows('urn:z'));
    await slow.promise;
    expect(state.cells[0].status).toBe('unchanged');
  });

  it('keeps the board through a failed refresh and marks it stale', async () => {
    const { state, deps } = board();
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    deps.mergePreview.mockRejectedValueOnce(new ApiError(500, 'offline'));
    await state.load();
    expect(state.phase).toBe('ready');
    expect(state.cells[0].status).toBe('changed');
    expect(state.stale[0]).toContain('offline');
    await state.load();
    expect(state.stale).toEqual([]);
  });

  it('clears the board when a refresh is refused', async () => {
    const { state, deps } = board();
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    state.open(state.cells[0].key);
    deps.mergePreview.mockRejectedValueOnce(new ApiError(403, 'forbidden'));
    await state.load();
    expect(state.phase).toBe('unauthorized');
    expect(state.groups).toEqual([]);
    expect(state.preview).toBeNull();
    expect(state.selected).toBeNull();
  });

  it('notices a commit made after the board was read', async () => {
    const { state, deps } = board();
    await state.setContext('ds', 'dev', 'main');
    await state.checkFresh();
    expect(state.stale).toEqual([]);
    deps.branches.mockResolvedValueOnce({
      dataset: 'ds',
      datasetId: 'x',
      branches: [branch('main', 5), branch('dev', 7)],
    });
    await state.checkFresh();
    expect(state.stale).toEqual(['main moved from commit 4 to 5.']);
  });

  it('keeps the parts it could read when the gate is refused', async () => {
    const { state } = board({
      requiredSuites: vi.fn(async () => {
        throw new ApiError(403, 'no');
      }),
    });
    await state.setContext('ds', 'dev', 'main');
    expect(state.phase).toBe('ready');
    expect(state.problems).toMatchObject([
      { part: 'The required gate suites', state: 'unauthorized' },
    ]);
    expect(state.cells).toHaveLength(1);
  });

  it('settles a failed comparison as unavailable and compares it again', async () => {
    const { state, deps } = board();
    deps.answer.mockRejectedValueOnce(new ApiError(410, 'history-gone'));
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0]).toMatchObject({ status: 'unavailable' });
    await state.compareCell(state.cells[0].key);
    expect(state.cells[0].status).toBe('changed');
  });

  it('drops the evidence of a row that was left', async () => {
    const late = deferred<{ added: number; removed: number; quads: [] }>();
    const diff = vi
      .fn()
      .mockResolvedValueOnce({ added: 0, removed: 0 })
      .mockReturnValueOnce(late.promise)
      .mockResolvedValue({ added: 2, removed: 0, quads: [] });
    const { state } = board({ diff });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    state.open(state.cells[0].key);
    const first = state.openRow(0);
    await state.openRow(1);
    late.resolve({ added: 9, removed: 9, quads: [] });
    await first;
    expect(state.evidenceRow).toBe(1);
    expect(state.evidence).toMatchObject({
      state: 'ready',
      value: { total: 2 },
    });
    // the first diff compares the run records of the heads
    expect(diff.mock.calls[1][1]).toMatchObject({
      fromBranch: 'main',
      from: 'commit:4',
      toBranch: 'dev',
      to: 'commit:7',
    });
  });

  it('runs a batch and leaves the rest until asked', async () => {
    const { state } = board({
      catalog: vi.fn(async () => ({
        queries: Array.from({ length: 60 }, (_, i) => stored(`q${i}`)),
      })),
    });
    await state.setContext('ds', 'dev', 'main');
    await vi.waitFor(() => expect(state.waiting).toBe(10));
    await vi.waitFor(() => expect(state.comparing).toBe(false));
    await state.compareMore();
    expect(state.waiting).toBe(0);
  });

  it('states a head difference when the run records differ or cannot be compared', async () => {
    const { state, deps } = board();
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(deps.diff.mock.calls[0]).toMatchObject([
      'ds',
      { graph: 'urn:x-sparkles:checks:runs', from: 'commit:4', to: 'commit:7' },
    ]);
    expect(state.headsOnly).toBeNull();
    expect(state.cells[0].reason).not.toContain('branch heads');

    deps.diff.mockResolvedValueOnce({ added: 3, removed: 0 });
    await state.load();
    await settled(state);
    expect(state.headsOnly).toContain('different gate run records');
    expect(state.cells[0].reason).toContain('branch heads, not the merge candidate');

    deps.diff.mockRejectedValueOnce(new ApiError(403, 'no'));
    await state.load();
    await settled(state);
    expect(state.headsOnly).toContain('could not be compared');
    expect(state.cells[0].reason).toContain('branch heads');
  });

  it('binds both reads of a pinned answer to the definition the suite names', async () => {
    const { state, deps } = board({
      requiredSuites: vi.fn(async () => [suite]),
      select: checks(pinned()),
      mergePreview: vi.fn(async () => passed(outcome())),
      // the latest version is an update, and the pinned one is not
      catalog: vi.fn(async () => ({
        queries: [
          { ...stored('q'), kind: 'UPDATE', version: { version: 5, created: '', digest: 'd5' } },
        ],
      })),
    });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0].status).toBe('changed');
    expect(state.gatesKnown).toBe(true);
    expect(deps.definition.mock.calls[0]).toMatchObject(['ds', 'q', { version: 1 }]);
    const reads = (deps.answer.mock.calls as unknown as [string, unknown][]).map((c) => c[1]);
    expect(reads.length).toBeGreaterThanOrEqual(2);
    for (const r of reads) expect(r).toMatchObject({ version: 1, digest: 'd-q' });
  });

  it('reads no answer of a definition that took over a pinned version', async () => {
    const { state, deps } = board({
      requiredSuites: vi.fn(async () => [suite]),
      select: checks(pinned('SELECT * {}')),
      mergePreview: vi.fn(async () => passed(outcome())),
    });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0]).toMatchObject({ status: 'unavailable' });
    expect(state.cells[0].reason).toContain('not the query the suite pinned');
    expect(deps.answer).not.toHaveBeenCalled();
  });

  it('looks a pinned definition up before it calls an up-to-date answer unchanged', async () => {
    const definition = vi.fn().mockRejectedValueOnce(new ApiError(404, 'no stored query'));
    definition.mockResolvedValue({ ...stored('q'), query: TEXT });
    const { state, deps } = board({
      requiredSuites: vi.fn(async () => [suite]),
      select: checks(pinned()),
      mergePreview: vi.fn(async () => ({ ...outcome(), upToDate: true })),
      definition,
    });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(state.cells[0].status).toBe('unavailable');
    await state.compareCell(state.cells[0].key);
    expect(state.cells[0].status).toBe('unchanged');
    expect(deps.answer).not.toHaveBeenCalled();
  });

  it('reports a catalog that the server could not read', async () => {
    const { state } = board({
      requiredSuites: vi.fn(async () => [suite]),
      select: checks(pinned()),
      mergePreview: vi.fn(async () => ({ ...outcome(), upToDate: true })),
      catalog: vi.fn(async () => ({ queries: [], warning: 'queries.json is malformed' })),
    });
    await state.setContext('ds', 'dev', 'main');
    expect(state.problems).toMatchObject([
      { part: 'The stored queries', message: 'queries.json is malformed' },
    ]);
    expect(state.cells.map((c) => c.status)).toEqual(['unavailable']);
  });

  it('does not call answers ungated when the checks could not be read', async () => {
    const { state } = board({
      requiredSuites: vi.fn(async () => [suite]),
      select: vi.fn(async () => {
        throw new ApiError(500, 'no');
      }),
    });
    await state.setContext('ds', 'dev', 'main');
    expect(state.gatesKnown).toBe(false);
    const many = Array.from({ length: 2001 }, (_, i) => ({ ...pinned(), check: iri(`urn:${i}`) }));
    const cut = board({ requiredSuites: vi.fn(async () => [suite]), select: checks(...many) });
    await cut.state.setContext('ds', 'dev', 'main');
    expect(cut.state.gatesKnown).toBe(false);
    cut.state.destroy();
  });

  it('runs one comparison of an answer at a time', async () => {
    const slow = deferred<SparklesResult>();
    const runs: string[] = [];
    const { state } = board({
      catalog: vi.fn(async () => ({
        queries: Array.from({ length: 6 }, (_, i) => stored(`q${i}`)),
      })),
      answer: vi.fn((_target: string, read: { name: string }) => {
        runs.push(read.name);
        return Number(read.name.slice(1)) < 3 ? slow.promise : Promise.resolve(rows('urn:a'));
      }),
    });
    await state.setContext('ds', 'dev', 'main');
    await vi.waitFor(() => expect(runs).toHaveLength(6));
    const [first, last] = [state.cells[0], state.cells[5]];
    // a running answer is not started again, and one ahead of its turn is not repeated
    await state.compareCell(first.key);
    await state.compareCell(last.key);
    expect(last.status).toBe('unchanged');
    slow.resolve(rows('urn:a'));
    await settled(state);
    for (const c of state.cells)
      expect([c.title, runs.filter((r) => r === c.title).length]).toEqual([c.title, 2]);
  });

  it('asks the target only for the proposals the source lists', async () => {
    const select = vi.fn(async (ds: string, sparql: string) =>
      ds === 'ds@dev' || sparql.includes('<urn:p1>') ? [{ id: iri('urn:p1'), doc: lit('{}') }] : [],
    );
    const { state } = board({ select });
    await state.setContext('ds', 'dev', 'main');
    await vi.waitFor(() =>
      expect(state.proposals).toMatchObject({ state: 'ready', value: { onTarget: 1 } }),
    );
    expect(select.mock.calls.map((c) => c[0])).toEqual(['ds@dev', 'ds']);
  });

  it('names the owner of each private query it runs', async () => {
    const mine = (owner: string): StoredQuery => ({ ...stored('q'), visibility: 'private', owner });
    const { state, deps } = board({
      catalog: vi.fn(async () => ({ queries: [mine('user:ana'), mine('user:bob')] })),
      answer: vi.fn(async (_target: string, read: { owner?: string }) => rows(`urn:${read.owner}`)),
    });
    await state.setContext('ds', 'dev', 'main');
    await settled(state);
    expect(new Set(state.cells.map((c) => c.key)).size).toBe(2);
    const owners = (deps.answer.mock.calls as unknown as [string, { owner?: string }][]).map(
      (c) => c[1].owner,
    );
    expect(owners.sort()).toEqual(['user:ana', 'user:ana', 'user:bob', 'user:bob']);

    const fetched = vi
      .spyOn(globalThis, 'fetch')
      .mockImplementation(async () => Response.json(rows('urn:a')));
    try {
      await queryWithReplay('ds', { name: 'q', owner: 'user:bob', values: {} });
      const headers = new Headers(fetched.mock.calls[0][1]?.headers);
      expect(headers.get('Sparkles-Query-Owner')).toBe('user:bob');
    } finally {
      fetched.mockRestore();
    }
  });
});
