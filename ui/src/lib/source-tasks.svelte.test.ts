import { beforeEach, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import { sourceCatalog } from './source-catalog.svelte';
import { forgetSourceTasks, retryOf, startSourceTask, taskConcerns } from './source-tasks.svelte';
import { list, readOnly, resource, sourceTask } from './sources-fixture';

let records = [resource('obo-go')];
let calls: string[] = [];
beforeEach(async () => {
  forgetSourceTasks();
  records = [resource('obo-go')];
  calls = [];
  vi.stubGlobal('fetch', async (path: string, init?: RequestInit) => {
    calls.push(`${init?.method ?? 'GET'} ${path}`);
    const body = path === '/$/resources' ? list(records) : sourceTask({ id: '2' });
    return new Response(JSON.stringify(body));
  });
  await sourceCatalog.refresh();
});

it('repeats the exact request that this tab started', async () => {
  const start = vi.fn(async () => sourceTask({ progress: { resource: '' } }));
  const task = await startSourceTask(['obo-go'], start);
  // the server has not named the resource yet
  expect(taskConcerns(task, 'obo-go')).toBe(true);
  expect(taskConcerns(task, 'other')).toBe(false);
  expect(retryOf(task)).toBeNull();
  await retryOf({ ...task, state: 'cancelled' })?.();
  expect(start).toHaveBeenCalledTimes(2);
});

it('does not take a task of a restarted server for its own', async () => {
  const task = await startSourceTask(['obo-go'], async () => sourceTask());
  const other = { ...task, startedAt: '2027-01-01T00:00:00Z', state: 'failed' as const };
  expect(retryOf(other)).toBeNull();
});

it('retries a check or a fetch of another tab, and no load, since its recipe is unknown', async () => {
  const failed = { state: 'failed' as const };
  await retryOf(sourceTask({ ...failed, kind: 'source-fetch' }))?.();
  expect(calls).toContain('POST /$/resources/obo-go/versions/2/fetch?async=true');
  await retryOf(sourceTask({ ...failed, kind: 'source-check' }))?.();
  expect(calls).toContain('POST /$/resources/obo-go/check?async=true');
  expect(retryOf(sourceTask({ ...failed, kind: 'source-load' }))).toBeNull();
  records = [readOnly(records[0])];
  await sourceCatalog.refresh();
  expect(retryOf(sourceTask({ ...failed, kind: 'source-fetch' }))).toBeNull();
});

it('checks the grants again when the server refuses a start', async () => {
  calls = [];
  const refused = new ApiError(403, 'forbidden');
  await expect(startSourceTask(['obo-go'], () => Promise.reject(refused))).rejects.toBe(refused);
  expect(calls).toContain('GET /$/resources');
});
