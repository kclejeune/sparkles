import { afterEach, expect, it, vi } from 'vitest';
import * as api from './api';
import { followTasks, taskFeed } from './tasks.svelte';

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
