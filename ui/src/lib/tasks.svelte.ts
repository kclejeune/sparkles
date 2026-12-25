// One poller of `GET /$/tasks` for the whole UI. Every task list and every page that
// waits for tasks to finish subscribes here, so the endpoint has a single timer however
// many of them are mounted. It polls fast while a task runs and backs off while none does.

import * as api from './api';
import { poll, type Poller, type PollRetry } from './poll';

/** While a task is queued or running. */
const BUSY_MS = 1000;
/** With no task running: the first delay, doubling up to the second. */
const IDLE_MS = 5000;
const MAX_IDLE_MS = 60_000;
/** The server lists a load once it has run this long, so a shorter one costs no request. */
const LOAD_LISTED_MS = 1000;
/** Between two looks for a load that is not listed yet. */
const LOAD_SEARCH_MS = 2000;

export const taskActive = (t: api.Task) => t.state === 'running' || t.state === 'queued';

type Listener = (tasks: api.Task[]) => void;

class TaskFeed {
  tasks = $state<api.Task[]>([]);
  error = $state<string | null>(null);
  /** Whether `tasks` is a list the server answered since the poller started. */
  loaded = $state(false);
  #listeners = new Set<Listener>();
  #request = 0;
  #poller: Poller | null = null;

  /**
   * Calls `fn` with every new list (and with the current one, if loaded) while
   * subscribed. The first subscriber starts the poller and the last one stops it.
   */
  subscribe(fn: Listener): () => void {
    this.#listeners.add(fn);
    if (!this.#poller)
      this.#poller = poll((retry) => this.#load(retry), {
        interval: BUSY_MS,
        idle: IDLE_MS,
        maxIdle: MAX_IDLE_MS,
      });
    else if (this.loaded) fn(this.tasks);
    return () => {
      this.#listeners.delete(fn);
      if (this.#listeners.size === 0) {
        this.#request++;
        this.#poller?.stop();
        this.#poller = null;
        // the list ages from here on, and the next subscriber must not take it as current
        this.loaded = false;
      }
    };
  }

  /** Load now (a task was just started) and poll fast again. */
  refresh(): Promise<void> {
    return this.#poller?.refresh() ?? Promise.resolve();
  }

  async #load(retry: PollRetry): Promise<boolean> {
    const request = ++this.#request;
    try {
      const list = await api.listTasks(retry);
      if (request !== this.#request) return false;
      list.sort((a, b) => (b.startedAt ?? '').localeCompare(a.startedAt ?? ''));
      this.tasks = list;
      this.loaded = true;
      this.error = null;
    } catch (e) {
      if (request !== this.#request) return false;
      this.error = api.errorMessage(e);
      return false;
    }
    for (const fn of this.#listeners) fn(this.tasks);
    return this.tasks.some(taskActive);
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
  return taskFeed.subscribe((list) => {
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

/**
 * Calls `fn` with the running task of the load that the request `requestId` waits for,
 * whenever the server reports its progress, until the returned function is called.
 */
export function followLoad(requestId: string, fn: (t: api.Task) => void): () => void {
  let search: ReturnType<typeof setInterval> | undefined;
  let unsubscribe: (() => void) | undefined;
  const start = setTimeout(() => {
    // The feed can call back at once, so the search starts first.
    search = setInterval(() => void taskFeed.refresh(), LOAD_SEARCH_MS);
    unsubscribe = taskFeed.subscribe((list) => {
      const task = list.find(
        (t) =>
          t.kind === 'load' &&
          taskActive(t) &&
          (t.detail as { requestId?: unknown } | undefined)?.requestId === requestId,
      );
      if (!task) return;
      clearInterval(search);
      fn(task);
    });
  }, LOAD_LISTED_MS);
  return () => {
    clearTimeout(start);
    clearInterval(search);
    unsubscribe?.();
  };
}
