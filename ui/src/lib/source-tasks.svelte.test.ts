import { beforeEach, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import { sourceCatalog } from './source-catalog.svelte';
import {
  forgetSourceTasks,
  mayCancelSource,
  retryOf,
  startSourceTask,
  taskConcerns,
} from './source-tasks.svelte';
import { list, readOnly, resource, sourceTask } from './sources-fixture';

let records = [resource('obo-go')];
let create: string[] = [];
let calls: string[] = [];
beforeEach(async () => {
  forgetSourceTasks();
  records = [resource('obo-go')];
  create = [];
  calls = [];
  vi.stubGlobal('fetch', async (path: string, init?: RequestInit) => {
    calls.push(`${init?.method ?? 'GET'} ${path}`);
    const body = path === '/$/resources' ? list(records, create) : sourceTask({ id: '2' });
    return new Response(JSON.stringify(body));
  });
  await sourceCatalog.refresh();
});

it('repeats the exact request that this tab started', async () => {
  const start = vi.fn(async () => sourceTask({ progress: { resource: '' } }));
  const task = await startSourceTask(['obo-go'], 'load', start);
  // the server has not named the resource yet
  expect(taskConcerns(task, 'obo-go')).toBe(true);
  expect(taskConcerns(task, 'other')).toBe(false);
  expect(retryOf(task)).toBeNull();
  await retryOf({ ...task, state: 'cancelled' })?.();
  expect(start).toHaveBeenCalledTimes(2);
});

it('does not take a task of a restarted server for its own', async () => {
  const task = await startSourceTask(['obo-go'], 'load', async () => sourceTask());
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
  await expect(startSourceTask(['obo-go'], 'load', () => Promise.reject(refused))).rejects.toBe(
    refused,
  );
  expect(calls).toContain('GET /$/resources');
});

it('cancels and retries under the current grants on each source of a task', async () => {
  records = [resource('obo-go'), resource('obo-chebi')];
  await sourceCatalog.refresh();
  const start = vi.fn(async () => sourceTask());
  const task = await startSourceTask(['obo-go', 'obo-chebi'], 'load', start);
  const failed = { ...task, state: 'failed' as const };
  expect(mayCancelSource(task)).toBe(true);
  const retry = retryOf(failed)!;
  // the other source of the load is read-only now, while the catalog still offers changes
  records = [resource('obo-go'), readOnly(resource('obo-chebi'))];
  await sourceCatalog.refresh();
  expect(mayCancelSource(task)).toBe(false);
  expect(retryOf(failed)).toBeNull();
  // a retry that was offered before the change sends nothing
  await expect(retry()).rejects.toThrow('Your access');
  expect(start).toHaveBeenCalledTimes(1);
});

it('lets only an administrator cancel a task whose source is unknown', async () => {
  const task = sourceTask({ id: '9', progress: { resource: '' } });
  expect(mayCancelSource(task)).toBe(false);
  create = ['*'];
  await sourceCatalog.refresh();
  expect(mayCancelSource(task)).toBe(true);
  expect(mayCancelSource({ ...task, cancellable: false })).toBe(false);
});

it('lets only an administrator cancel a load that this tab does not know in full', async () => {
  records = [resource('obo-go'), readOnly(resource('obo-chebi'))];
  await sourceCatalog.refresh();
  // the load may also have obo-chebi, though it transfers obo-go now
  const load = sourceTask({ id: '9' });
  expect(mayCancelSource(load)).toBe(false);
  // the other kinds work on the one resource that they name
  expect(mayCancelSource(sourceTask({ id: '9', kind: 'source-fetch' }))).toBe(true);
  const known = await startSourceTask(['obo-go'], 'load', async () => load);
  expect(mayCancelSource(known)).toBe(true);
  forgetSourceTasks();
  expect(mayCancelSource(known)).toBe(false);
  records = [resource('obo-go'), resource('obo-chebi')];
  create = ['*'];
  await sourceCatalog.refresh();
  expect(mayCancelSource(load)).toBe(true);
});

it('reads the resources of a bundle again before each start', async () => {
  records = [resource('obo-go'), resource('obo-chebi'), readOnly(resource('obo-pato'))];
  await sourceCatalog.refresh();
  let closure = ['obo-go', 'obo-chebi'];
  const wanted = vi.fn(async () => closure);
  const start = vi.fn(async () => sourceTask());
  const task = await startSourceTask(wanted, 'load', start);
  expect(taskConcerns(task, 'obo-chebi')).toBe(true);
  const retry = retryOf({ ...task, state: 'failed' })!;
  // the version was added again with an import that the caller may only read, or not see
  for (const id of ['obo-pato', 'hidden']) {
    closure = ['obo-go', id];
    await expect(retry()).rejects.toThrow('Your access');
  }
  wanted.mockRejectedValueOnce(new ApiError(409, 'hidden-dependency'));
  await expect(retry()).rejects.toThrow('hidden-dependency');
  expect(start).toHaveBeenCalledTimes(1);
  closure = ['obo-go'];
  await retry();
  expect(start).toHaveBeenCalledTimes(2);
  // the task that the retry started has the new resources
  expect(taskConcerns(task, 'obo-chebi')).toBe(false);
});
