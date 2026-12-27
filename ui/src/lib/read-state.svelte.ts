// The state of one read that a panel keeps on screen: what it last read, when, and what
// became of the newest attempt. A panel shows one of six phases, so a failed or refused read
// never looks like an empty result.

import { ApiError, routeMissing } from './api';
import type { PollRetry } from './poll';
import { isAbort, LatestRun } from './supersede';

export type ReadPhase =
  /** Nothing read yet, and no attempt has failed. */
  | 'loading'
  /** The newest attempt succeeded, recently enough. */
  | 'ready'
  /** An earlier answer, after a failed attempt or without a recent one. */
  | 'stale'
  /** The read failed and there is no earlier answer. */
  | 'unavailable'
  /** The server refused the caller (`401`, `403`). */
  | 'unauthorized'
  /** The server has no such route. */
  | 'unsupported';

export type ReadFailure = Extract<ReadPhase, 'unavailable' | 'unauthorized' | 'unsupported'>;

/** Whether `e` is the server's answer that it has no dataset `ds`. */
export function datasetMissing(e: unknown, ds: string): boolean {
  if (!(e instanceof ApiError) || e.status !== 404) return false;
  // A server without a `/$/…` route takes `$` for the dataset, so the name has to match.
  const named = /^no such dataset: \/?(.*)$/i.exec(e.message);
  return named?.[1] === ds;
}

/** What a failed read of dataset `ds` means. */
export function readFailure(e: unknown, ds: string): ReadFailure {
  if (e instanceof ApiError && (e.status === 401 || e.status === 403)) return 'unauthorized';
  if (routeMissing(e) && !datasetMissing(e, ds)) return 'unsupported';
  return 'unavailable';
}

/** A read of one dataset, repeated by a poller, a refresh or a change of dataset. */
export class DatasetRead<T> {
  data = $state.raw<T | null>(null);
  error = $state.raw<unknown>(null);
  /** When `data` was read (ms since the epoch), 0 before. */
  at = $state(0);
  loading = $state(false);
  /** The dataset the state belongs to. */
  ds = $state<string | null>(null);
  #outdated = $state(false);
  #runs = new LatestRun();
  readonly #read: (ds: string, signal?: AbortSignal, retry?: PollRetry) => Promise<T>;
  readonly #staleAfter: number;

  constructor(
    read: (ds: string, signal?: AbortSignal, retry?: PollRetry) => Promise<T>,
    /** The age in ms past which an answer counts as stale. */
    staleAfter: number,
  ) {
    this.#read = read;
    this.#staleAfter = staleAfter;
  }

  /**
   * Read `ds`, which gives up any read in progress. Another dataset clears the state at once.
   * Returns the answer when it was put on screen, and null when it failed or was superseded.
   */
  async load(ds: string, retry?: PollRetry): Promise<T | null> {
    if (ds !== this.ds) this.#reset(ds);
    const owns = this.#runs.claim('read');
    this.loading = true;
    try {
      const next = await this.#read(ds, this.#runs.signal('read'), retry);
      if (!owns()) return null;
      this.data = next;
      this.at = Date.now();
      this.error = null;
      this.#outdated = false;
      return next;
    } catch (e) {
      if (!owns() || isAbort(e)) return null;
      this.error = e;
      // The caller may no longer see the earlier answer, or it describes nothing any more.
      if (readFailure(e, ds) !== 'unavailable' || datasetMissing(e, ds)) {
        this.data = null;
        this.at = 0;
      }
      return null;
    } finally {
      if (owns()) this.loading = false;
    }
  }

  /** The state changed on the server: what is on screen is stale until the next answer. */
  invalidate(): void {
    this.#runs.abortAll();
    this.loading = false;
    this.#outdated = true;
  }

  /** Give up the read in progress (the page closes). */
  stop(): void {
    this.#runs.abortAll();
    this.loading = false;
  }

  /** Forget the answer and the read in progress, since the caller may no longer see them. */
  clear(): void {
    this.loading = false;
    this.#reset(null);
  }

  phase(now: number): ReadPhase {
    if (this.data === null)
      return this.error === null ? 'loading' : readFailure(this.error, this.ds ?? '');
    const old = now - this.at > this.#staleAfter;
    return this.error !== null || this.#outdated || old ? 'stale' : 'ready';
  }

  #reset(ds: string | null) {
    this.#runs.abortAll();
    this.ds = ds;
    this.data = null;
    this.error = null;
    this.at = 0;
    this.#outdated = false;
  }
}
