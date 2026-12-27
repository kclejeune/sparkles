// The source tasks that this tab started, over the one poller of `/$/tasks`. The server names
// the resource of a task only once it reports progress, and never the request that started
// it, so both are kept here for the resource's page and for Retry.

import { app, toasts } from './app.svelte';
import { sourceCatalog } from './source-catalog.svelte';
import * as api from './sources-api';
import type { SourceTask } from './sources-api';
import { isSourceTask, sourceTaskLabel, taskOf, taskOutcome } from './sources';
import { followTasks, taskActive, taskFeed } from './tasks.svelte';

type Start = () => Promise<SourceTask>;
type Started = { resources: string[]; start: Start };

/** A restarted server gives out the same ids again. */
const keyOf = (t: SourceTask) => `${t.id} ${t.startedAt}`;

const started = new Map<string, Started>();
const MAX_STARTED = 200;

/** Start an operation on `resources` and follow its task. A refusal rejects. */
export async function startSourceTask(
  resources: readonly string[],
  start: Start,
): Promise<SourceTask> {
  try {
    const task = await start();
    started.set(keyOf(task), { resources: [...resources], start });
    if (started.size > MAX_STARTED) started.delete(started.keys().next().value!);
    void taskFeed.refresh();
    return task;
  } catch (e) {
    sourceCatalog.noteFailure(e);
    throw e;
  }
}

/** Whether `t` works on the resource `id`. */
export const taskConcerns = (t: SourceTask, id: string): boolean =>
  taskOf(t, id) || (started.get(keyOf(t))?.resources.includes(id) ?? false);

/**
 * How to run a failed or cancelled task again, or null when its request is unknown. A check
 * and a fetch follow from the resource that the task names. The recipe of a load and the
 * target of a promotion are known only to the tab that started them.
 */
export function retryOf(t: SourceTask): (() => Promise<SourceTask>) | null {
  if (taskActive(t) || t.state === 'done') return null;
  const mine = started.get(keyOf(t));
  if (mine) return () => startSourceTask(mine.resources, mine.start);
  const p = t.detail?.progress;
  const record = p?.resource ? sourceCatalog.find(p.resource) : undefined;
  if (!p || !record) return null;
  const actions = record.access?.actions ?? [];
  if (t.kind === 'source-check' && actions.includes('check'))
    return () => startSourceTask([p.resource], () => api.checkSource(p.resource));
  if (t.kind === 'source-fetch' && actions.includes('fetch'))
    return () => startSourceTask([p.resource], () => api.fetchVersion(p.resource, p.version));
  return null;
}

/** Forget the requests of an earlier caller. */
export const forgetSourceTasks = () => started.clear();

/** While subscribed, a source task that ends refreshes the catalog and is announced. */
export const followSourceTasks = (): (() => void) =>
  followTasks((t) => {
    if (!isSourceTask(t)) return;
    const said = `${sourceTaskLabel(t)} ${t.state === 'done' ? 'finished' : t.state}`;
    toasts.push(
      t.state === 'failed' ? 'error' : t.state === 'done' ? 'success' : 'info',
      said,
      taskOutcome(t) ?? undefined,
    );
    void sourceCatalog.changed();
    if (t.kind === 'source-load' || t.kind === 'source-mirror') void app.refreshDatasets();
  }, isSourceTask);
