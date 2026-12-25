import { expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import type { Task } from './api';
import TaskList from './components/TaskList.svelte';
import TaskProgress from './components/TaskProgress.svelte';
import { taskFeed } from './tasks.svelte';

vi.mock('$app/state', () => ({ page: { url: new URL('http://localhost/') } }));

const load: Task = {
  id: '7',
  kind: 'load',
  dataset: 'ds',
  state: 'running',
  startedAt: '2026-01-01T00:00:00Z',
  progress: 0.42,
  phase: 'indexing',
  message: 'indexing · 1.2M quads',
};

/** A running task of every other long operation, as the server reports it. */
const counted: Partial<Task>[] = [
  { kind: 'backup-create', phase: 'uploading', message: 'uploading · 120 of 310 MB · 3 reused' },
  { kind: 'backup-restore', phase: 'downloading', message: 'downloading · 1.2 GiB of 3.4 GiB' },
  { kind: 'backup-verify', phase: 'checking', message: 'checking · 12 of 40 blobs' },
  { kind: 'backup-copy', phase: 'copying', message: 'copying · 1 of 3 backups' },
  { kind: 'backup', phase: 'writing quads', message: 'writing quads · 1.2M of 8.4M quads' },
  { kind: 'compact', phase: 'merging permutations', message: 'merging permutations · 1 of 6 rows' },
  { kind: 'clone', phase: 'copying quads', message: 'copying quads · 1.2M of 8.4M quads' },
  { kind: 'text-rebuild', phase: 'building the full-text index' },
  { kind: 'geo-index', phase: 'building the spatial index' },
  { kind: 'vector-index', phase: 'building the vector index' },
  { kind: 'algo-run', phase: 'writing batches', message: 'writing batches · 2 of 9 batches' },
];

/** Work without a known total, which never has an estimate. */
const uncounted: Partial<Task>[] = [
  { kind: 'reason', phase: 'reasoning', message: 'reasoning' },
  { kind: 'view-build', phase: 'evaluating the view' },
  { kind: 'algo-run', phase: 'computing', message: 'computing' },
];

const views = {
  TaskProgress: (task: Task) => render(TaskProgress, { props: { task } }).body,
  TaskList: (task: Task) => {
    taskFeed.tasks = [task];
    return render(TaskList, { props: {} }).body;
  },
};

for (const [name, show] of Object.entries(views)) {
  it(`${name} shows how far a load is and the time it still needs`, () => {
    const body = show({ ...load, estimatedRemainingMs: 14_000 });
    expect(body).toContain('aria-valuenow="42"');
    expect(body).toContain('width: 42%');
    expect(body).toContain('42%');
    expect(body).toContain('indexing · 1.2M quads');
    expect(body).toContain('~14s remaining');
  });

  it(`${name} leaves the time out without an estimate or after the end`, () => {
    expect(show(load)).toContain('42%');
    expect(show(load)).not.toContain('remaining');
    const done = show({ ...load, state: 'done', progress: 1, estimatedRemainingMs: 14_000 });
    expect(done).not.toContain('remaining');
    expect(show({ ...load, message: undefined })).toContain('indexing');
  });

  it.each(counted)(`${name} shows the counted work of a $kind task`, (fields) => {
    const task = { ...load, message: undefined, ...fields };
    const body = show({ ...task, estimatedRemainingMs: 125_000 });
    expect(body).toContain('aria-valuenow="42"');
    expect(body).toContain('width: 42%');
    expect(body).toContain(task.message ?? task.phase);
    expect(body).toMatch(/~2m[^<]* remaining/);
  });

  it.each(uncounted)(`${name} shows the phase alone of a $kind task that is $phase`, (fields) => {
    const body = show({ ...load, message: undefined, ...fields });
    expect(body).toContain('role="progressbar"');
    expect(body).toContain(fields.phase);
    expect(body).not.toContain('remaining');
  });

  it(`${name} draws an empty bar for a task that reports no fraction`, () => {
    const body = show({ ...load, kind: 'compact', progress: undefined });
    expect(body).toContain('role="progressbar"');
    expect(body).not.toContain('aria-valuenow');
    expect(body).toContain('width: 0%');
  });
}
