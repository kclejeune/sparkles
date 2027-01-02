// The source tasks that this tab started, over the one poller of `/$/tasks`. The server names
// the resource of a task only once it reports progress, and never the request that started
// it, so both are kept here for the resource's page and for Retry.

import { untrack } from 'svelte';
import { app, toasts } from './app.svelte';
import { callerSessionKey } from './auth';
import { auth } from './auth.svelte';
import { poll } from './poll';
import { sourceCatalog } from './source-catalog.svelte';
import * as api from './sources-api';
import type { SourceAction, SourceTask } from './sources-api';
import { isSourceTask, sourceTaskLabel, taskOf, taskOutcome } from './sources';
import { followTasks, taskActive, taskFeed } from './tasks.svelte';

/**
 * Sends the request. `beforeSend` goes to the API function, which runs it right before the
 * request leaves. It throws when the caller or a grant changed since the attempt began.
 */
type Start = (beforeSend: () => void) => Promise<SourceTask>;
/**
 * What an operation relies on besides the caller and the grants on its resources. It is
 * called once at the start of each attempt, before any wait. What it returns throws when the
 * attempt must not go on.
 */
type Watch = () => () => void;
/**
 * The resources that an operation works on, or a read of them for one whose resources can
 * change between two starts. The read runs before every start, so a retry never relies on an
 * earlier answer.
 */
type Resources = readonly string[] | (() => Promise<string[]>);
type Started = {
  resources: string[];
  wanted: Resources;
  action: SourceAction;
  start: Start;
  watch?: Watch;
};

/** A restarted server gives out the same ids again. */
const keyOf = (t: SourceTask) => `${t.id} ${t.startedAt}`;

const started = new Map<string, Started>();
const MAX_STARTED = 200;

/** The action that starting, cancelling and retrying a task of each kind needs. */
const ACTIONS: Record<string, SourceAction> = {
  'source-load': 'load',
  'source-check': 'check',
  'source-fetch': 'fetch',
  'source-pin': 'fetch',
  'source-mirror': 'mirror',
};

/**
 * Start an operation that needs `action` on each of `wanted`, and follow its task. A
 * refusal rejects, and so does a grant that no longer covers the operation. An attempt
 * belongs to the caller who began it, and goes no further once that caller is read again.
 * None begins during such a read, since the next caller may be another.
 */
export async function startSourceTask(
  wanted: Resources,
  action: SourceAction,
  start: Start,
  watch?: Watch,
  // Only the current attempt belongs to the view. A retry takes its own lease.
  beforeSend?: () => void,
): Promise<SourceTask> {
  const tenure = auth.tenure;
  const caller = callerSessionKey(auth.who);
  const unconfirmed = auth.caller === null;
  const watched = watch?.();
  try {
    if (unconfirmed)
      throw new Error('Your access is being checked, so nothing was sent. Try again.');
    const resources = typeof wanted === 'function' ? await wanted() : [...wanted];
    const check = () => {
      if (tenure.aborted || callerSessionKey(auth.who) !== caller)
        throw new Error('Your access changed, so nothing was sent.');
      sourceCatalog.demand(resources, action);
      watched?.();
      beforeSend?.();
    };
    check();
    const task = await start(check);
    // the answer to an earlier caller gives the present one nothing to retry or cancel
    if (!tenure.aborted && callerSessionKey(auth.who) === caller) {
      started.set(keyOf(task), { resources, wanted, action, start, watch });
      if (started.size > MAX_STARTED) started.delete(started.keys().next().value!);
      void taskFeed.refresh();
    }
    return task;
  } catch (e) {
    if (!tenure.aborted) sourceCatalog.noteFailure(e);
    throw e;
  }
}

/** Whether `t` works on the resource `id`. */
export const taskConcerns = (t: SourceTask, id: string): boolean =>
  taskOf(t, id) || (started.get(keyOf(t))?.resources.includes(id) ?? false);

/**
 * Whether the caller may stop `t`, which takes the task's action on every resource that it is
 * known to work on. A load names only the resource that it transfers now, so one that this tab
 * did not start may have others, and only administrators stop it. They also stop a task whose
 * resource is unknown or gone.
 */
export function mayCancelSource(t: SourceTask): boolean {
  const action = ACTIONS[t.kind];
  if (!action || !t.cancellable || !taskActive(t)) return false;
  const named = t.detail?.progress?.resource;
  const mine = started.get(keyOf(t));
  const ids = new Set(mine?.resources);
  if (named) ids.add(named);
  if (sourceCatalog.admin)
    return [...ids].every((id) => !sourceCatalog.find(id) || sourceCatalog.permits([id], action));
  if (action === 'load' && !mine) return false;
  return sourceCatalog.permits([...ids], action);
}

/**
 * How to run a failed or cancelled task again, or null when its request is unknown. A check
 * and a fetch follow from the resource that the task names. The recipe of a load and the
 * target of a promotion are known only to the tab that started them.
 */
export type Retry = (beforeSend?: () => void) => Promise<SourceTask>;
export function retryOf(t: SourceTask): Retry | null {
  if (taskActive(t) || t.state === 'done') return null;
  const mine = started.get(keyOf(t));
  if (mine)
    return sourceCatalog.permits(mine.resources, mine.action)
      ? (check) => startSourceTask(mine.wanted, mine.action, mine.start, mine.watch, check)
      : null;
  const p = t.detail?.progress;
  // a pin trusts what it downloads, so only the person who asked for it repeats it
  if (t.kind === 'source-pin') return null;
  const action = ACTIONS[t.kind];
  if (!p || !sourceCatalog.permits([p.resource], action)) return null;
  if (action === 'check')
    return (check) =>
      startSourceTask(
        [p.resource],
        action,
        (send) => api.checkSource(p.resource, send),
        undefined,
        check,
      );
  if (action === 'fetch')
    return (check) =>
      startSourceTask(
        [p.resource],
        action,
        (send) => api.fetchVersion(p.resource, p.version, send),
        undefined,
        check,
      );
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

/** The shell follows the catalog for the current session. */
export function watchSourceCatalog() {
  if (!auth.loaded) return;
  if (auth.reader === null) {
    // A fresh whoami may still name the same session after its source grants
    // changed. Wait for the new probe before offering any of its old actions.
    untrack(() => sourceCatalog.reset());
    return;
  }
  if (sourceCatalog.use(callerSessionKey(auth.who))) forgetSourceTasks();
  const p = poll((retry) => sourceCatalog.refresh(retry), { interval: 30_000, maxIdle: 60_000 });
  return () => p.stop();
}
