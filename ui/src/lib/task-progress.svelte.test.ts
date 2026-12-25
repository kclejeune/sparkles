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
}
