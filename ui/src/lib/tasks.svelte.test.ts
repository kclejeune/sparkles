import { afterEach, expect, it, vi } from 'vitest';
import * as api from './api';
import { followLoad, followTasks, taskFeed } from './tasks.svelte';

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

it('follows the load of one request once the server lists it', async () => {
  vi.useFakeTimers();
  const load = (requestId: string, state: api.Task['state'], progress: number) =>
    ({
      id: requestId,
      dataset: 'ds',
      kind: 'load',
      state,
      progress,
      detail: { requestId },
    }) as api.Task;
  const list = vi
    .spyOn(api, 'listTasks')
    .mockResolvedValueOnce([load('other', 'running', 0.9)])
    .mockResolvedValueOnce([task('ds', 'running'), load('mine', 'running', 0.2)])
    .mockResolvedValueOnce([load('mine', 'running', 0.6)])
    .mockResolvedValue([load('mine', 'done', 1)]);
  const seen: (number | undefined)[] = [];
  const stop = followLoad('mine', (t) => seen.push(t.progress));
  try {
    await vi.advanceTimersByTimeAsync(900);
    expect(list).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(200);
    expect(seen).toEqual([]);
    await vi.advanceTimersByTimeAsync(6000);
    expect(seen).toEqual([0.2, 0.6]);
  } finally {
    stop();
  }
  const calls = list.mock.calls.length;
  await vi.advanceTimersByTimeAsync(120_000);
  expect(list).toHaveBeenCalledTimes(calls);
  vi.useRealTimers();
});

it('makes no request for a load that ends before it could be listed', async () => {
  vi.useFakeTimers();
  const list = vi.spyOn(api, 'listTasks').mockResolvedValue([]);
  const stop = followLoad('mine', () => {});
  await vi.advanceTimersByTimeAsync(500);
  stop();
  await vi.advanceTimersByTimeAsync(10_000);
  expect(list).not.toHaveBeenCalled();
  vi.useRealTimers();
});
