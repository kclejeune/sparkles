// Interleavings of the release board's reads: a branch or dataset switch, a refresh and the
// comparisons, each against replies that arrive late.
import { describe, expect, it, vi, type Mock } from 'vitest';
import { ApiError, type MergeOutcome, type SparklesResult, type StoredQuery } from './api';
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
    storedQueries: vi.fn(async () => [stored('q')]),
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
    expect(diff.mock.calls[0][1]).toMatchObject({
      fromBranch: 'main',
      from: 'commit:4',
      toBranch: 'dev',
      to: 'commit:7',
    });
  });

  it('runs a batch and leaves the rest until asked', async () => {
    const { state } = board({
      storedQueries: vi.fn(async () => Array.from({ length: 60 }, (_, i) => stored(`q${i}`))),
    });
    await state.setContext('ds', 'dev', 'main');
    await vi.waitFor(() => expect(state.waiting).toBe(10));
    await vi.waitFor(() => expect(state.comparing).toBe(false));
    await state.compareMore();
    expect(state.waiting).toBe(0);
  });
});
