// Keeps the three deltas of the scrub panel in step with the time slider. Every move claims
// the position, which aborts the reads of the move before it and disowns their replies, so
// a slow answer for an earlier commit can never replace the answer for the current one.
import { commitParent } from './commits';
import { LatestRun } from './supersede';
import {
  RECORDED_UNSUPPORTED,
  scrubFailure,
  type Failure,
  type HierarchyDelta,
  type Meaning,
  type ScrubReads,
  type ShapesDelta,
  type Surface,
  type SurfaceName,
} from './time-scrub';
import type { EntailmentDiff } from './api';
import type { Range } from './timeline';

/**
 * The commits the slider rests on. They are numbers, never `head`, so that a write in the
 * meantime cannot make the deltas describe another commit than the slider shows.
 */
export type Position = {
  to: number;
  /** The left handle in compare mode, or null to compare `to` with its parent. */
  from: number | null;
};

/** Held arrow keys pass through many commits. Only one the slider rests on is read. */
const SETTLE_MS = 120;

export class TimeScrub {
  hierarchy = $state.raw<Surface<HierarchyDelta>>({ status: 'loading' });
  entailments = $state.raw<Surface<EntailmentDiff>>({ status: 'loading' });
  shapes = $state.raw<Surface<ShapesDelta>>({ status: 'loading' });
  meaning = $state<Meaning>('current');
  /** The commits compared at the current position, once known. */
  range = $state.raw<Range | null>(null);
  /** How long the last completed move took to read, for the pace of Play. */
  lastReadMs = $state(0);
  busy = $derived(
    [this.hierarchy, this.entailments, this.shapes].some(
      (s) => s.status === 'loading' || s.status === 'stale',
    ),
  );
  /** A read failed in a way that reading again might fix. */
  failed = $derived(
    [this.hierarchy, this.entailments, this.shapes].some(
      (s) => s.status === 'unavailable' && s.retry,
    ),
  );

  #runs = new LatestRun();
  #position: Position | null = null;
  #disposed = false;

  constructor(
    private reads: ScrubReads,
    private settleMs = SETTLE_MS,
  ) {}

  /** The handle left the position it rested on: what is shown is about another commit now. */
  hold(): () => boolean {
    if (this.#disposed) return () => false;
    const owns = this.#runs.claim('position');
    this.range = null;
    this.hierarchy = held(this.hierarchy);
    this.entailments = held(this.entailments);
    this.shapes = held(this.shapes);
    return owns;
  }

  /**
   * The commits could not be listed, so there is no position to read. `refresh` does nothing
   * until the slider names one again.
   */
  lost(e: unknown): void {
    if (this.#disposed) return;
    this.hold();
    this.#position = null;
    this.hierarchy = this.entailments = this.shapes = scrubFailure('commit', e);
  }

  /** The handle came to rest: read the deltas of its position. */
  async move(position: Position): Promise<void> {
    if (this.#disposed) return;
    this.#position = { ...position };
    const owns = this.hold();
    const signal = this.#runs.signal('position');
    const recorded = this.meaning === 'recorded';
    const under = recorded ? this.reads.recorded : this.reads;
    if (!under) {
      this.entailments = RECORDED_UNSUPPORTED;
      this.shapes = RECORDED_UNSUPPORTED;
    }
    await new Promise((r) => setTimeout(r, this.settleMs));
    if (!owns()) return;
    const started = performance.now();
    const failAll = (f: Failure) => {
      this.hierarchy = f;
      if (under) this.entailments = this.shapes = f;
    };
    let range: Range;
    try {
      const commit = await this.reads.commit(`commit:${position.to}`, signal);
      if (!owns()) return;
      if (commit?.seq !== position.to)
        throw new Error(`The server did not confirm that it read commit ${position.to}.`);
      const from = position.from ?? commitParent(commit);
      if (from == null) {
        return failAll({
          status: 'unavailable',
          message: `Commit ${commit.seq} has no earlier commit to compare with.`,
          retry: false,
        });
      }
      range = { from, to: commit.seq };
    } catch (e) {
      if (owns()) failAll(scrubFailure('commit', e));
      return;
    }
    this.range = range;
    const read = async <T>(
      name: SurfaceName,
      load: (range: Range, signal?: AbortSignal) => Promise<T>,
      show: (s: Surface<T>) => void,
    ) => {
      try {
        const value = await load(range, signal);
        if (owns()) show({ status: 'ready', value, range });
      } catch (e) {
        if (owns()) show(scrubFailure(name, e));
      }
    };
    await Promise.all([
      read('hierarchy', this.reads.hierarchy, (s) => (this.hierarchy = s)),
      under && read('entailments', under.entailments, (s) => (this.entailments = s)),
      under && read('shapes', under.shapes, (s) => (this.shapes = s)),
    ]);
    if (owns()) this.lastReadMs = performance.now() - started;
  }

  /** The slider has named a position to read. */
  get placed(): boolean {
    return this.#position !== null;
  }

  /** Read the current position again, after a failure. */
  async refresh(): Promise<void> {
    if (this.#position) await this.move(this.#position);
  }

  setMeaning(meaning: Meaning): Promise<void> {
    this.meaning = meaning;
    return this.refresh();
  }

  /** The panel is gone: abort its reads for good. No later call starts another. */
  dispose(): void {
    this.#disposed = true;
    this.#runs.abortAll();
  }
}

/** A delta stays on screen as stale. A failure was about the old position and goes. */
function held<T>(s: Surface<T>): Surface<T> {
  if (s.status === 'ready') return { ...s, status: 'stale' };
  return s.status === 'stale' ? s : { status: 'loading' };
}
