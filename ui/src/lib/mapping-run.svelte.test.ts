import { describe, expect, it, vi } from 'vitest';
import { ApiError, type Task } from './api';
import { MappingRunState, type MappingRunDeps } from './mapping-run.svelte';
import type { MappingPreview, MappingRun, StoredMapping } from './mappings';

const revision = { datasetId: 'd', branchId: 'd', commit: 7 };
const answer: MappingRun = {
  mapping: 'people',
  version: 1,
  mode: 'add',
  rows: 1,
  quads: 1,
  warnings: [],
};
const mapping = (version = 1, files = ['people.csv'], graphs: string[] | null = []) =>
  ({
    name: 'people',
    kind: 'rml',
    version: { version, created: '', digest: '' },
    summary: { kind: 'rml', triplesMaps: 1, files, connections: [], graphs, warnings: [] },
  }) as StoredMapping;
const preview = (outcome = 'commit') =>
  ({ dryRun: true, wouldCommit: true, outcome, head: 7 }) as MappingPreview;
const file = new File(['id'], 'people.csv');

function setup(deps: Partial<MappingRunDeps> = {}) {
  const d = {
    preview: vi.fn(async () => ({ preview: preview(), revision })),
    run: vi.fn(async () => ({ run: answer })),
    poll: 0,
    ...deps,
  };
  const s = new MappingRunState(d as Partial<MappingRunDeps>);
  s.open('org', mapping());
  return { s, d };
}

describe('a mapping run', () => {
  it('needs the files, then a preview, then runs on the previewed head', async () => {
    const { s, d } = setup();
    const finished = vi.fn();
    s.onfinished = finished;
    expect(s.blocked).toMatch(/people\.csv/);
    await s.dryRun();
    expect(d.preview).not.toHaveBeenCalled();
    s.setFile('people.csv', file);
    expect(s.blocked).toBeNull();
    await s.run();
    expect(d.run).not.toHaveBeenCalled();
    await s.dryRun();
    expect(s.ready).toBe(true);
    await s.run();
    expect(d.run).toHaveBeenCalledWith(
      'org',
      expect.objectContaining({ name: 'people' }),
      expect.anything(),
      [{ name: 'people.csv', file }],
      revision,
    );
    expect(s.result).toEqual(answer);
    expect(s.ready).toBe(false);
    expect(finished).toHaveBeenCalledWith('org', 'people');
  });

  it('discards the preview when an input changes, but not for the commit note', async () => {
    const { s } = setup();
    s.setFile('people.csv', file);
    for (const change of [
      () => s.set({ mode: 'replace' }),
      () => s.setExtra([file]),
      () => s.setFile('people.csv', new File([''], 'b.csv')),
      () => s.open('org@dev', mapping()),
      () => s.open('org@dev', mapping(2)),
    ]) {
      await s.dryRun();
      s.set({ note: 'x' });
      expect(s.ready).toBe(true);
      change();
      expect(s.preview).toBeNull();
      expect(s.ready).toBe(false);
    }
    // the files stay for another branch and another version of the same mapping
    expect(s.missing).toEqual([]);
    s.open('other', mapping());
    expect(s.missing).toEqual(['people.csv']);
  });

  it('keeps the preview when the listing is read again', async () => {
    const { s } = setup();
    s.setFile('people.csv', file);
    await s.dryRun();
    s.open('org', mapping());
    expect(s.ready).toBe(true);
  });

  it('ignores the answer of a preview that an input change overtook', async () => {
    let answerNow!: (v: unknown) => void;
    const { s } = setup({ preview: (() => new Promise((r) => (answerNow = r))) as never });
    s.setFile('people.csv', file);
    const p = s.dryRun();
    s.set({ graph: 'http://g' });
    answerNow({ preview: preview(), revision });
    await p;
    expect(s.preview).toBeNull();
    expect(s.busy).toBeNull();
  });

  it.each([
    ['add', null],
    ['replace', null],
    ['replace', { ...revision, commit: 6 }],
  ] as const)('holds a run in mode %s back on the revision %o', async (mode, at) => {
    const { s, d } = setup({
      preview: (async () => ({ preview: preview(), revision: at })) as never,
    });
    s.setFile('people.csv', file);
    s.set({ mode });
    await s.dryRun();
    expect(s.preview).not.toBeNull();
    expect(s.ready).toBe(false);
    expect(s.unverified).toBe(true);
    await s.run();
    expect(d.run).not.toHaveBeenCalled();
  });

  it.each([
    ['an answer', false],
    ['a task', true],
    ['a failure', false],
  ])('leaves the form alone when %s arrives after another mapping opened', async (kind, task) => {
    let settle!: () => void;
    const getTask = vi.fn();
    const { s } = setup({
      run: (() =>
        new Promise((done, fail) => {
          settle = () =>
            kind === 'a failure'
              ? fail(new ApiError(412, 'moved'))
              : done(task ? { task: { id: '4', state: 'running' } } : { run: answer });
        })) as never,
      getTask: getTask as never,
    });
    const finished = vi.fn();
    s.onfinished = finished;
    s.setFile('people.csv', file);
    await s.dryRun();
    const running = s.run();
    s.open('other', mapping());
    settle();
    await running;
    expect(finished).not.toHaveBeenCalled();
    expect(getTask).not.toHaveBeenCalled();
    expect([s.result, s.task, s.error, s.busy]).toEqual([null, null, null, null]);
  });

  it('does not run a refused preview, or replace graphs it cannot name', async () => {
    const { s, d } = setup({
      preview: (async () => ({ preview: preview('rejected'), revision })) as never,
    });
    s.setFile('people.csv', file);
    await s.dryRun();
    await s.run();
    expect(d.run).not.toHaveBeenCalled();
    s.open('org', mapping(2, [], null));
    s.set({ mode: 'replace' });
    expect(s.blocked).toMatch(/single graph/);
    s.set({ graph: 'http://g' });
    expect(s.blocked).toBeNull();
  });

  it.each([
    [412, /nothing was written/],
    [0, /may have committed/],
    [422, /refused/],
  ])('explains a run that failed with %i, and asks for a new preview', async (status, text) => {
    const { s } = setup({
      run: (async () => {
        throw new ApiError(status, 'refused');
      }) as never,
    });
    s.setFile('people.csv', file);
    await s.dryRun();
    await s.run();
    expect(s.error).toMatch(text);
    expect(s.ready).toBe(false);
  });

  it('follows the task of a long run and reads its counts', async () => {
    const states: Partial<Task>[] = [
      { state: 'running', progress: 0.5 },
      { state: 'done', detail: answer },
    ];
    const { s } = setup({
      run: (async () => ({ task: { id: '4', state: 'queued' } })) as never,
      getTask: (async () => ({ id: '4', ...states.shift() })) as never,
    });
    s.setFile('people.csv', file);
    await s.dryRun();
    await s.run();
    expect(s.result).toMatchObject({ rows: 1, quads: 1 });
    expect(s.task).toBeNull();
  });

  it('cancels the task, and reports a cancelled or failed run', async () => {
    let state = 'running';
    const cancelTask = vi.fn(async () => (state = 'cancelled'));
    const { s } = setup({
      run: (async () => ({ task: { id: '4', state: 'running' } })) as never,
      getTask: (async () => {
        await s.cancel();
        return { id: '4', state };
      }) as never,
      cancelTask: cancelTask as never,
    });
    s.setFile('people.csv', file);
    await s.dryRun();
    await s.run();
    expect(cancelTask).toHaveBeenCalledWith('4');
    expect(s.error).toBe('The run was cancelled.');
    expect(s.result).toBeNull();
  });
});
