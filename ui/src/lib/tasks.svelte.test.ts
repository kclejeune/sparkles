import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as api from './api';
import { followLoad, followTasks, taskFeed, taskMatchesDatasetTarget } from './tasks.svelte';

afterEach(() => vi.restoreAllMocks());

const task = (dataset: string, state: api.Task['state']) =>
  ({ id: dataset, dataset, state, kind: 'compact' }) as api.Task;

it('ignores a list received after the last listener left, including after a new subscription', async () => {
  const old = Promise.withResolvers<api.Task[]>();
  const current = task('org', 'done');
  vi.spyOn(api, 'listTasks').mockReturnValueOnce(old.promise).mockResolvedValue([current]);
  const stop = taskFeed.subscribe(() => {});
  stop();
  const listener = vi.fn();
  const detach = taskFeed.subscribe(listener);
  try {
    await taskFeed.refresh();
    const calls = listener.mock.calls.length;
    old.resolve([task('old', 'done')]);
    await old.promise;
    expect(listener).toHaveBeenCalledTimes(calls);
    expect(taskFeed.tasks).toEqual([current]);
  } finally {
    detach();
  }
});
it('tracks only matching tasks through a poll error and terminal transition', async () => {
  const done = vi.fn();
  vi.spyOn(api, 'listTasks')
    .mockResolvedValueOnce([task('org', 'running'), task('org@other', 'running')])
    .mockRejectedValueOnce(new Error('offline'))
    .mockResolvedValue([task('org', 'done'), task('org@other', 'done')]);
  const stop = followTasks(done, (t) => t.dataset === 'org');
  try {
    await taskFeed.refresh();
    expect(taskFeed.error).toContain('offline');
    expect(done).not.toHaveBeenCalled();
    await taskFeed.refresh();
    await taskFeed.refresh();
    expect(done).toHaveBeenCalledExactlyOnceWith(task('org', 'done'));
  } finally {
    stop();
  }
});

it('does not take the tasks of a failed or stopped feed as newly finished', async () => {
  const done = vi.fn();
  const list = vi
    .spyOn(api, 'listTasks')
    .mockRejectedValueOnce(new Error('offline'))
    .mockResolvedValue([task('org', 'done')]);
  const first = taskFeed.subscribe(() => {});
  // joins while the poller runs and before any list was read
  let follower = () => {};
  try {
    await vi.waitFor(() => expect(taskFeed.error).toContain('offline'));
    expect(taskFeed.loaded).toBe(false);
    follower = followTasks(done);
    await taskFeed.refresh();
    expect(taskFeed.loaded).toBe(true);
    expect(done).not.toHaveBeenCalled();
    list.mockResolvedValue([task('new', 'done'), task('org', 'done')]);
    await taskFeed.refresh();
    expect(done).toHaveBeenCalledExactlyOnceWith(task('new', 'done'));
  } finally {
    first();
    follower();
  }
  // the list ages once nobody polls it
  expect(taskFeed.loaded).toBe(false);
});

describe('followLoad', () => {
  const mine = { requestId: 'r1', dataset: 'ds', branch: 'dev', branchId: 'b1' };
  const load = (progress: number, changes: Partial<api.Task> = {}, detail: object = {}) =>
    ({
      id: '1',
      dataset: 'ds',
      kind: 'load',
      state: 'running',
      progress,
      detail: { requestId: 'r1', branch: 'dev', branchId: 'b1', ...detail },
      ...changes,
    }) as api.Task;

  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('reports the progress of its load once the server lists it, and stops with the upload', async () => {
    const list = vi
      .spyOn(api, 'listTasks')
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([task('ds', 'running'), load(0.2)])
      .mockResolvedValueOnce([load(0.6)])
      .mockResolvedValue([load(1, { state: 'done' })]);
    const seen: (number | undefined)[] = [];
    const stop = followLoad(mine, (t) => seen.push(t.progress));
    await vi.advanceTimersByTimeAsync(900);
    expect(list).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(200);
    expect(list).toHaveBeenCalledTimes(1);
    // No task runs in the first lists, and the feed still polls every second.
    await vi.advanceTimersByTimeAsync(2000);
    expect(seen).toEqual([0.2]);
    await vi.advanceTimersByTimeAsync(3000);
    expect(seen).toEqual([0.2, 0.6]);
    stop();
    const calls = list.mock.calls.length;
    await vi.advanceTimersByTimeAsync(120_000);
    expect(list).toHaveBeenCalledTimes(calls);
  });

  it('makes no request for a load that ends before it could be listed', async () => {
    const list = vi.spyOn(api, 'listTasks').mockResolvedValue([]);
    const stop = followLoad(mine, () => {});
    await vi.advanceTimersByTimeAsync(500);
    stop();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(list).not.toHaveBeenCalled();
  });

  it('takes only the load of its own request and destination', async () => {
    const list = vi.spyOn(api, 'listTasks');
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    for (const others of [
      [load(0.1, {}, { requestId: 'r2' })],
      [load(0.1, { dataset: 'other' })],
      [load(0.1, {}, { branch: 'main' })],
      [load(0.1, {}, { branchId: 'b2' })],
      [load(0.1, { kind: 'compact' })],
      [load(0.1, { detail: undefined })],
    ])
      list.mockResolvedValueOnce(others);
    list.mockResolvedValue([load(0.1, { id: '3', dataset: 'other' }), load(0.4)]);
    await vi.advanceTimersByTimeAsync(6500);
    expect(list).toHaveBeenCalledTimes(6);
    expect(seen).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1000);
    expect(seen).toHaveBeenCalledExactlyOnceWith(load(0.4));
    stop();
  });

  it('stays with the task it found when another one matches later', async () => {
    const other = load(0.7, { id: '2' });
    vi.spyOn(api, 'listTasks')
      .mockResolvedValueOnce([load(0.2)])
      .mockResolvedValueOnce([other, load(0.4)])
      .mockResolvedValue([other, load(1, { state: 'done' })]);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(5000);
    expect(seen.mock.calls).toEqual([[load(0.2)], [load(0.4)]]);
    stop();
  });

  it('ignores a task of another load that has the id of its own', async () => {
    // A restarted server numbers its tasks from the start.
    vi.spyOn(api, 'listTasks')
      .mockResolvedValueOnce([load(0.2)])
      .mockResolvedValue([load(0.7, { dataset: 'other' }, { requestId: 'r2' })]);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(5000);
    expect(seen).toHaveBeenCalledExactlyOnceWith(load(0.2));
    stop();
  });

  it('follows none of several matching tasks, even when one of them is left', async () => {
    const other = load(0.7, { id: '2' });
    const list = vi
      .spyOn(api, 'listTasks')
      .mockResolvedValueOnce([load(0.2), other])
      .mockResolvedValueOnce([load(1, { state: 'done' }), other])
      .mockResolvedValue([other]);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(5000);
    expect(list.mock.calls.length).toBeGreaterThan(3);
    expect(seen).not.toHaveBeenCalled();
    stop();
  });

  it('does not take another task for one that finished before it was seen running', async () => {
    const done = load(1, { state: 'done' });
    vi.spyOn(api, 'listTasks')
      .mockResolvedValueOnce([done])
      .mockResolvedValue([load(0.3, { id: '2' }), done]);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(5000);
    expect(seen).not.toHaveBeenCalled();
    stop();
  });

  it('matches by branch name when the upload named no branch id', async () => {
    vi.spyOn(api, 'listTasks').mockResolvedValue([load(0.4)]);
    const seen = vi.fn();
    const stop = followLoad({ ...mine, branchId: undefined }, seen);
    await vi.advanceTimersByTimeAsync(1100);
    expect(seen).toHaveBeenCalledOnce();
    stop();
  });

  it('wakes a feed that has backed off, which backs off again afterwards', async () => {
    const list = vi.spyOn(api, 'listTasks').mockResolvedValue([]);
    const detach = taskFeed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(40_000);
    const idle = list.mock.calls.length;
    const stop = followLoad(mine, () => {});
    await vi.advanceTimersByTimeAsync(1100);
    expect(list).toHaveBeenCalledTimes(idle + 1);
    await vi.advanceTimersByTimeAsync(3000);
    expect(list).toHaveBeenCalledTimes(idle + 4);
    stop();
    await vi.advanceTimersByTimeAsync(5000);
    expect(list.mock.calls.length).toBeLessThanOrEqual(idle + 6);
    detach();
  });

  it('makes no request while the page is hidden', async () => {
    const page = Object.assign(new EventTarget(), { visibilityState: 'hidden' });
    vi.stubGlobal('document', page);
    const show = (state: string) => {
      page.visibilityState = state;
      page.dispatchEvent(new Event('visibilitychange'));
    };
    const list = vi.spyOn(api, 'listTasks').mockResolvedValue([load(0.4)]);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(list).not.toHaveBeenCalled();
    show('visible');
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toHaveBeenCalledOnce();
    show('hidden');
    const calls = list.mock.calls.length;
    await vi.advanceTimersByTimeAsync(30_000);
    expect(list).toHaveBeenCalledTimes(calls);
    stop();
  });

  it('waits for a sign-in that defers automatic requests', async () => {
    const signIn = Promise.withResolvers<void>();
    const list = vi.spyOn(api, 'listTasks').mockImplementationOnce(async (retry) => {
      retry?.deferUntil(signIn.promise);
      throw new Error('signed out');
    });
    list.mockResolvedValue([load(0.4)]);
    const detach = taskFeed.subscribe(() => {});
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(list).toHaveBeenCalledTimes(1);
    signIn.resolve();
    await vi.advanceTimersByTimeAsync(1100);
    expect(seen).toHaveBeenCalled();
    stop();
    detach();
  });

  it('adds no request to one in flight and ignores its answer after the upload', async () => {
    const answer = Promise.withResolvers<api.Task[]>();
    const list = vi.spyOn(api, 'listTasks').mockReturnValue(answer.promise);
    const seen = vi.fn();
    const stop = followLoad(mine, seen);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(list).toHaveBeenCalledTimes(1);
    stop();
    answer.resolve([load(0.4)]);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(seen).not.toHaveBeenCalled();
    expect(list).toHaveBeenCalledTimes(1);
  });
});

describe('taskMatchesDatasetTarget', () => {
  it('matches default-branch targets while rejecting explicit non-main detail.branch tasks', () => {
    expect(taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'main' } }, 'foaf')).toBe(
      true,
    );
    expect(taskMatchesDatasetTarget({ dataset: 'foaf' }, 'foaf')).toBe(true);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf', detail: {} }, 'foaf')).toBe(true);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: '' } }, 'foaf')).toBe(
      true,
    );
    expect(taskMatchesDatasetTarget({ dataset: 'foaf@main' }, 'foaf')).toBe(true);
    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'main' } }, 'foaf@main'),
    ).toBe(true);

    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'staging' } }, 'foaf'),
    ).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'dev' } }, 'foaf')).toBe(
      false,
    );
    expect(taskMatchesDatasetTarget({ dataset: 'foaf@dev' }, 'foaf')).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: 'other' }, 'foaf')).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: '' }, 'foaf')).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf' }, '')).toBe(false);
  });

  it('matches named-branch targets by branch-qualified dataset, detail.branch, or bare fallback', () => {
    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'dev' } }, 'foaf@dev'),
    ).toBe(true);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf@dev' }, 'foaf@dev')).toBe(true);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf' }, 'foaf@dev')).toBe(true);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf', detail: null }, 'foaf@dev')).toBe(true);

    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'staging' } }, 'foaf@dev'),
    ).toBe(false);
    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf', detail: { branch: 'main' } }, 'foaf@dev'),
    ).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf@staging' }, 'foaf@dev')).toBe(false);
    expect(taskMatchesDatasetTarget({ dataset: 'foaf@main' }, 'foaf@dev')).toBe(false);
    expect(
      taskMatchesDatasetTarget({ dataset: 'foaf@dev', detail: { branch: 'staging' } }, 'foaf@dev'),
    ).toBe(false);
  });
});
