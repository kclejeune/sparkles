// The live plan of one run on the query page: when it is followed, what it shows so far,
// and how it is stopped.

import type { PlanNode } from './api';
import {
  applyProgress,
  cancelRunning,
  followProgress,
  livePlan,
  type LiveProgress,
} from './progress';

/** A query that ends sooner shows its result without a live plan and opens no stream. */
export const LIVE_AFTER_MS = 1000;
/** How long a stopped query's last counts are waited for. */
const LAST_COUNTS_MS = 1000;

export class LiveRun {
  progress = $state.raw<LiveProgress | null>(null);
  plan = $derived.by<PlanNode | null>(() => (this.progress ? livePlan(this.progress) : null));
  /** What the person asked for when stopping the query. */
  stopping = $state<'stop' | 'explain' | null>(null);
  /** Whether the person chose the live plan or another tab, once they chose. */
  chosen = $state<boolean | null>(null);

  /** The text that runs, or null for a saved query, whose text the page does not have. */
  readonly text: string | null;
  #closed = new AbortController();
  #timer: ReturnType<typeof setTimeout> | undefined;
  #followed: Promise<unknown> = Promise.resolve();
  #settled: Promise<void> = Promise.resolve();
  #stopped: Promise<void> | undefined;

  constructor(text: string | null) {
    this.text = text;
  }

  /** Follow the query under the id it is sent with. */
  follow(id: string) {
    this.#timer = setTimeout(() => {
      this.#followed = followProgress(
        id,
        (e) => (this.progress = applyProgress(this.progress, e)),
        this.#closed.signal,
      );
    }, LIVE_AFTER_MS);
  }

  /**
   * Resolves once the last counts of a stopped query are there, or a second after the stop.
   * The query's own response can fail before the stream has told how the query ended, so
   * whoever handles that failure waits for this before `close`.
   */
  get settled(): Promise<void> {
    return this.#settled;
  }

  /**
   * Cancel the query by id and wait a moment for its last counts. The caller then gives up
   * its request, which cancels the query too when the cancellation did not arrive.
   */
  stop(how: 'stop' | 'explain'): Promise<void> {
    if (this.#stopped) return this.#stopped;
    if (!this.progress) return Promise.resolve();
    this.stopping = how;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const late = new Promise<void>((done) => (timer = setTimeout(done, LAST_COUNTS_MS)));
    this.#settled = Promise.race([this.#followed.then(() => {}), late]).finally(() =>
      clearTimeout(timer),
    );
    // a cancellation that fails leaves it to the caller, who gives up the request
    const cancelled = cancelRunning(this.progress.id, this.progress.registration).then(
      () => this.#settled,
      () => {},
    );
    return (this.#stopped = Promise.race([cancelled, this.#settled]));
  }

  /** The run is over: nothing more is read. */
  close() {
    clearTimeout(this.#timer);
    this.#closed.abort();
  }
}
