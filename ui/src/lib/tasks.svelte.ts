// One poller of `GET /$/tasks` for the whole UI. Every task list and every page that
// waits for tasks to finish subscribes here, so the endpoint has a single timer however
// many of them are mounted. It polls fast while a task runs and backs off while none does.

import { untrack } from 'svelte';
import * as api from './api';
import { graphRestricted, principalKey } from './auth';
import { auth } from './auth.svelte';
import { splitTarget } from './branches';
import { poll, type Poller, type PollRetry } from './poll';

/** While a task is queued or running. */
const BUSY_MS = 1000;
/** With no task running: the first delay, doubling up to the second. */
const IDLE_MS = 5000;
const MAX_IDLE_MS = 60_000;
/** The server lists a load once it has run this long, so a shorter one costs no request. */
const LOAD_LISTED_MS = 1000;

export const taskActive = (t: api.Task) => t.state === 'running' || t.state === 'queued';

/** Explicit branch name recorded in a task's `detail` object (e.g. `load` tasks), if any. */
function taskDetailBranch(t: Pick<api.Task, 'detail'>): string | null {
  if (!t.detail || typeof t.detail !== 'object' || Array.isArray(t.detail)) return null;
  const branch = (t.detail as Record<string, unknown>).branch;
  if (typeof branch !== 'string') return null;
  const trimmed = branch.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * Whether `t` belongs to dataset `target` (`name` for `main`, or `name@branch` for a named
 * branch). Branch-qualified task datasets must match the target branch, and bare-dataset tasks
 * with explicit `detail.branch` metadata (such as `load` tasks) must match that branch too.
 * Bare-dataset tasks without `detail.branch` (such as clones and index builds) keep the
 * bare-name fallback.
 */
export function taskMatchesDatasetTarget(
  t: Pick<api.Task, 'dataset' | 'detail'>,
  target: string,
): boolean {
  if (!target || !t.dataset) return false;
  const wanted = splitTarget(target);
  if (!wanted.name) return false;
  const detailBranch = taskDetailBranch(t);
  if (t.dataset.includes('@')) {
    const taskTarget = splitTarget(t.dataset);
    return (
      taskTarget.name === wanted.name &&
      taskTarget.branch === wanted.branch &&
      (detailBranch === null || detailBranch === wanted.branch)
    );
  }
  if (t.dataset !== wanted.name) return false;
  return detailBranch === null || detailBranch === wanted.branch;
}

type Listener = (tasks: api.Task[]) => void;

/** Whose tasks a list holds: the caller with the grants that decide what the server lists. */
export const taskScope = () =>
  JSON.stringify([
    principalKey(auth.who),
    auth.who?.server,
    auth.who?.datasets,
    auth.who?.restricted,
  ]);
/** The scope a list can be read for, or null while the caller is read again. */
const readableScope = () => (auth.rechecking || auth.error !== null ? null : taskScope());

/**
 * Who may see `task`, which the present caller started: the same caller, while they can read
 * the whole of its dataset. A task can arrive after its caller lost that grant, and then nobody sees it.
 */
export function taskAudience(task: api.Task): () => boolean {
  const sees = () => {
    if (!task.dataset) return auth.hasServer('server-admin');
    // a task is about the whole dataset, so nobody who sees only some of its graphs sees it
    const reads = (ds: string | null | undefined) =>
      auth.can(ds, 'read') && !graphRestricted(auth.who, ds);
    // whoever reads the dataset that a clone or a restore makes follows the task from there
    const makes = task.kind === 'clone' || task.kind === 'backup-restore';
    return reads(task.dataset) || (makes && reads(task.target));
  };
  const by = untrack(() => principalKey(auth.who));
  return () => principalKey(auth.who) === by && sees();
}

/** Whether the caller may cancel `t`, which takes admin on its dataset. */
export const mayCancelTask = (t: api.Task): boolean =>
  t.cancellable === true &&
  taskActive(t) &&
  (t.dataset ? auth.can(t.dataset, 'admin') : auth.hasServer('server-admin'));

type Read = { by: string; tasks: api.Task[]; error: string | null; loaded: boolean };

class TaskFeed {
  #read = $state.raw<Read>({ by: '', tasks: [], error: null, loaded: false });
  /** What was read for the present caller. Nobody sees the tasks of an earlier one. */
  #own = $derived.by((): Read => {
    const by = taskScope();
    return this.#read.by === by ? this.#read : { by, tasks: [], error: null, loaded: false };
  });
  #listeners = new Set<Listener>();
  /** The subscribers that wait for a task that is not listed yet. */
  #searches = 0;
  #request = 0;
  #poller: Poller | null = null;
  #unwatch: (() => void) | null = null;

  get tasks(): api.Task[] {
    return this.#own.tasks;
  }
  set tasks(tasks: api.Task[]) {
    this.#read = { ...this.#own, tasks };
  }
  get error(): string | null {
    return this.#own.error;
  }
  /** Whether `tasks` is a list the server answered since the poller started. */
  get loaded(): boolean {
    return this.#own.loaded;
  }

  #start() {
    this.#request++;
    this.#poller?.stop();
    this.#poller = poll((retry) => this.#load(retry), {
      interval: BUSY_MS,
      idle: IDLE_MS,
      maxIdle: MAX_IDLE_MS,
      when: () => readableScope() !== null,
    });
  }

  /**
   * Reads the list at once for another caller, or for other grants. The same caller confirmed
   * again leaves the schedule alone, since a list that is refused has the caller read again.
   */
  #watch() {
    let known = untrack(readableScope);
    return $effect.root(() => {
      $effect(() => {
        const now = readableScope();
        if (now === null || now === known) return;
        known = now;
        untrack(() => this.#start());
      });
    });
  }

  /**
   * Calls `fn` with every new list (and with the current one, if loaded) while
   * subscribed. The first subscriber starts the poller and the last one stops it.
   */
  subscribe(fn: Listener): () => void {
    this.#listeners.add(fn);
    if (!this.#poller) {
      this.#start();
      this.#unwatch = this.#watch();
    } else if (this.loaded) fn(this.tasks);
    return () => {
      this.#listeners.delete(fn);
      if (this.#listeners.size === 0) {
        this.#request++;
        this.#poller?.stop();
        this.#poller = null;
        this.#unwatch?.();
        this.#unwatch = null;
        // the list ages from here on, and the next subscriber must not take it as current
        this.#read = { ...this.#read, loaded: false };
      }
    };
  }

  /**
   * Like `subscribe`, for a task that the server is about to list. The feed polls at its
   * fast rate until this subscription ends, on the same terms as while a task runs.
   */
  search(fn: Listener): () => void {
    this.#searches++;
    // A poller that backed off could be a minute from its next run.
    this.#poller?.wake();
    const unsubscribe = this.subscribe(fn);
    let ended = false;
    return () => {
      if (ended) return;
      ended = true;
      this.#searches--;
      unsubscribe();
    };
  }

  /** Load now (a task was just started) and poll fast again. */
  refresh(): Promise<void> {
    return this.#poller?.refresh() ?? Promise.resolve();
  }

  async #load(retry: PollRetry): Promise<boolean> {
    const request = ++this.#request;
    // a subscriber's own effect does not follow the caller through this
    const by = untrack(readableScope);
    if (by === null) return false;
    const { tenure } = auth;
    const owns = () => request === this.#request && by === taskScope();
    try {
      const list = await api.listTasks(retry);
      if (!owns()) return false;
      // a list that arrives after a new read of the caller may be another caller's, and the
      // next one is due soon
      if (tenure.aborted) return true;
      list.sort((a, b) => (b.startedAt ?? '').localeCompare(a.startedAt ?? ''));
      this.#read = { by, tasks: list, loaded: true, error: null };
    } catch (e) {
      if (!owns()) return false;
      this.#read = { ...this.#own, error: api.errorMessage(e) };
      return false;
    }
    for (const fn of this.#listeners) fn(this.tasks);
    return this.#searches > 0 || this.tasks.some(taskActive);
  }
}

export const taskFeed = new TaskFeed();

/**
 * Calls `ondone` for each task that finishes while subscribed: one seen running, or one
 * that started and finished between two polls and passes `mine`.
 */
export function followTasks(
  ondone: (t: api.Task) => void,
  mine: (t: api.Task) => boolean = () => true,
): () => void {
  const running = new Set<string>();
  const seen = new Set<string>();
  let first = true;
  let by = taskScope();
  return taskFeed.subscribe((list) => {
    // the tasks of another caller are new to this one, and none of them just finished
    if (by !== taskScope()) {
      by = taskScope();
      first = true;
      running.clear();
      seen.clear();
    }
    for (const t of list) {
      if (!mine(t)) continue;
      if (taskActive(t)) running.add(t.id);
      else if (running.has(t.id) || (!first && !seen.has(t.id))) {
        running.delete(t.id);
        ondone(t);
      }
      seen.add(t.id);
    }
    first = false;
  });
}

/** The load that an upload waits for. */
export type LoadRequest = {
  /** The `X-Request-Id` that the upload sent. */
  requestId: string;
  dataset: string;
  branch: string;
  /** The branch's id, when the upload named one. */
  branchId?: string;
};

function isLoad(t: api.Task, load: LoadRequest): boolean {
  if (t.kind !== 'load' || t.dataset !== load.dataset) return false;
  const detail = t.detail as Record<string, unknown> | null | undefined;
  return (
    detail?.requestId === load.requestId &&
    detail.branch === load.branch &&
    (load.branchId === undefined || detail.branchId === load.branchId)
  );
}

/**
 * Calls `fn` with the running task of `load` whenever the server reports its progress,
 * until the returned function is called. Other clients can send the same request id, so
 * the first list with a match decides: a single match is followed by its id from then on,
 * and several are never told apart. A task that has finished counts as a match too, since
 * the answer to its upload can still be on the way.
 */
export function followLoad(load: LoadRequest, fn: (t: api.Task) => void): () => void {
  let unsubscribe: (() => void) | undefined;
  /** The id of the followed task, or `null` when several tasks matched. */
  let id: string | null | undefined;
  const start = setTimeout(() => {
    unsubscribe = taskFeed.search((list) => {
      if (id === undefined) {
        const found = list.filter((t) => isLoad(t, load));
        if (found.length === 0) return;
        id = found.length === 1 ? found[0].id : null;
      }
      // A restarted server gives out the same ids again.
      const task = list.find((t) => t.id === id && isLoad(t, load));
      if (task && taskActive(task)) fn(task);
    });
  }, LOAD_LISTED_MS);
  return () => {
    clearTimeout(start);
    unsubscribe?.();
  };
}
