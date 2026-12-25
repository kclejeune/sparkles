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
/** How long a stop waits for the last counts before it gives up the request. */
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
   * Cancel the query by id and wait a moment for its last counts. The caller then gives up
   * its request, which cancels the query too when the cancellation did not arrive.
   */
  async stop(how: 'stop' | 'explain') {
    if (this.stopping || !this.progress) return;
    this.stopping = how;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // a cancellation that fails leaves it to the caller, who gives up the request
    const ended = cancelRunning(this.progress.id, this.progress.registration).then(
      () => this.#followed,
      () => {},
    );
    await Promise.race([ended, new Promise((done) => (timer = setTimeout(done, LAST_COUNTS_MS)))]);
    clearTimeout(timer);
  }

  /** The run is over: nothing more is read. */
  close() {
    clearTimeout(this.#timer);
    this.#closed.abort();
  }
}
