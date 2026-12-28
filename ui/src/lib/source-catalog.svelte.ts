// What the caller may see of the resource catalog (spec C30, phase 3C), shared by the shell's
// navigation, the Sources pages and the Sources tab of a dataset.
//
// The list of resources is also the capability probe. A caller without a grant gets `404`,
// and nothing else is asked about a source until the probe has answered. Every answer
// replaces what is kept, so a source that a grant change hides leaves no cached record.

import { untrack } from 'svelte';
import { ApiError, errorMessage } from './api';
import { app } from './app.svelte';
import { auth } from './auth.svelte';
import type { PollRetry } from './poll';
import { DatasetRead } from './read-state.svelte';
import * as sources from './sources-api';
import { allows } from './sources';
import type { Resource, ResourceList, ResourceUsage, SourceAction } from './sources-api';
import { LatestRun } from './supersede';

export type CatalogPhase =
  /** The probe has not answered yet. */
  | 'unknown'
  /** The caller has no grant, or the server has no catalog. */
  | 'hidden'
  | 'visible'
  /** The probe failed and there is no earlier answer. */
  | 'failed';

/** Usage reads walk the manifests of every dataset, so only a few run at once. */
const MAX_READS = 4;
const USAGE_STALE_MS = 10 * 60_000;

export type MirrorTarget = Pick<sources.SourceBinding, 'dataset' | 'graph' | 'version'> & {
  stay: number | null;
};
type Usage = ResourceUsage & { mirrors: MirrorTarget[] };

const usageRead = () =>
  new DatasetRead<Usage>(async (key, signal, retry) => {
    // Usage identifies a mirror by name. Never bind an old answer to a new
    // dataset that took that name while the request was in flight.
    const stay = app.datasetStaySnapshot();
    const usage = await sources.resourceUsage(key, { signal, retry });
    const mirrors = usage.bindings
      .filter((b) => b.mirror)
      .map(({ dataset, graph, version }) => ({ dataset, graph, version, stay: stay(dataset) }));
    return { ...usage, mirrors };
  }, USAGE_STALE_MS);
/** What {@link SourceCatalog.usage} answers for a resource that the caller does not see. */
const NO_USAGE = usageRead();

/** Whether `e` says that a resource is hidden from the caller or does not exist. */
export const sourceGone = (e: unknown): boolean =>
  e instanceof ApiError && e.status === 404 && e.code !== 'no-such-version';

class SourceCatalog {
  phase = $state<CatalogPhase>('unknown');
  resources = $state.raw<Resource[]>([]);
  access = $state.raw<ResourceList['access'] | null>(null);
  /** Why the newest probe failed, while an earlier answer may still show. */
  error = $state<string | null>(null);
  /** Bumped when a source operation may have changed schedules, usage or stored bytes. */
  epoch = $state(0);

  /**
   * What the caller may see and do, as text. It changes with a grant and not with a record,
   * so an answer that the server redacted for the caller is good while it stays the same.
   */
  readonly grants = $derived(
    JSON.stringify([this.phase, this.access, this.resources.map((r) => [r.id, r.access])]),
  );

  /** The caller that the state belongs to. */
  #session: string | null = null;
  #json = '';
  #runs = new LatestRun();
  #usage = new Map<string, DatasetRead<Usage>>();
  /** Bumped when `#usage` gains or loses entries, so that views take the new ones. */
  #entries = $state(0);
  #queue = $state<string[]>([]);
  #reading = 0;

  get visible(): boolean {
    return this.phase === 'visible';
  }

  /** Whether the caller administers the catalog. */
  get admin(): boolean {
    return this.access?.admin === true;
  }

  find(id: string): Resource | undefined {
    return this.resources.find((r) => r.id === id);
  }

  /** Whether the caller may do `action` on each of `ids` now. */
  permits(ids: readonly string[], action: SourceAction): boolean {
    return ids.length > 0 && ids.every((id) => allows(this.find(id), action));
  }

  /**
   * Refuse a change that the newest grants no longer cover. A dialog calls this as it submits,
   * since a grant can change between its opening and the request.
   */
  demand(ids: readonly string[], action: SourceAction): void {
    if (!this.permits(ids, action))
      throw new Error('Your access to the source changed, so nothing was sent.');
  }

  /** Forget everything when another caller signs in. True when the caller changed. */
  use(session: string | null): boolean {
    if (session === this.#session) return false;
    this.#session = session;
    untrack(() => this.reset());
    return true;
  }

  /** Back to the state before the first probe. */
  reset(): void {
    this.#runs.abortAll();
    this.#forget('unknown');
  }

  /** Asks what the caller may see now. True when the answer differs from the last one. */
  async refresh(retry?: PollRetry): Promise<boolean> {
    if (auth.loaded && auth.reader === null) return false;
    const owns = this.#runs.claim('probe');
    try {
      const list = await sources.listResources({ signal: this.#runs.signal('probe'), retry });
      if (!owns()) return false;
      const text = JSON.stringify(list);
      const changed = text !== this.#json || this.phase !== 'visible';
      if (changed) {
        this.#json = text;
        const resources = list.resources ?? [];
        this.#align(resources);
        this.access = list.access ?? null;
        this.resources = resources;
        this.phase = 'visible';
      }
      this.error = null;
      return changed;
    } catch (e) {
      if (!owns()) return false;
      if (e instanceof ApiError && (e.status === 404 || e.status === 403)) {
        const changed = this.phase !== 'hidden';
        this.#forget('hidden');
        return changed;
      }
      this.error = errorMessage(e);
      if (this.phase === 'unknown') this.phase = 'failed';
      return false;
    }
  }

  /** A source operation ended: the records, and all that is read beside them, may differ. */
  async changed(): Promise<void> {
    const { tenure } = auth;
    await this.refresh();
    if (tenure.aborted) return;
    this.epoch++;
    this.readUsage(
      [...this.#usage].filter(([, r]) => r.data !== null || r.error !== null).map(([id]) => id),
      true,
    );
  }

  /** Check the caller's grants again when a request found a source missing. */
  noteFailure(e: unknown): void {
    if (sourceGone(e) || (e instanceof ApiError && e.status === 403)) void this.refresh();
  }

  /** The usage of `id`, empty until {@link readUsage} fills it. */
  usage(id: string): DatasetRead<Usage> {
    void this.#entries;
    return this.#usage.get(id) ?? NO_USAGE;
  }

  /** The usage answers read so far for the visible resources. */
  usages(ids: readonly string[] = this.resources.map((r) => r.id)): ResourceUsage[] {
    return ids.flatMap((id) => this.usage(id).data ?? []);
  }

  /**
   * Whether the usage of every one of `ids` is known in full. A read that waits, runs or
   * failed, or an answer that the server calls incomplete, may lack a source of a graph.
   */
  knows(ids: readonly string[]): boolean {
    return ids.every((id) => {
      const read = this.usage(id);
      return (
        read.data?.complete === true &&
        read.error === null &&
        !read.loading &&
        !this.#queue.includes(id)
      );
    });
  }

  /** Read the usage of `ids`: those not asked for yet, or all of them with `again`. */
  readUsage(ids: readonly string[], again = false): void {
    // an effect that asks for usage must not run again because of the answers
    untrack(() => {
      for (const id of ids) {
        if (!this.find(id) || this.#queue.includes(id)) continue;
        const read = this.usage(id);
        if (!again && (read.data !== null || read.error !== null || read.loading)) continue;
        this.#queue.push(id);
      }
      this.#pump();
    });
  }

  #pump(): void {
    while (this.#reading < MAX_READS) {
      const id = this.#queue.shift();
      if (id === undefined) return;
      const read = this.usage(id);
      this.#reading++;
      void read.load(id).finally(() => {
        this.#reading--;
        if (this.#usage.get(id) === read && read.error !== null) this.noteFailure(read.error);
        this.#pump();
      });
    }
  }

  /**
   * Keep one usage read for each of `resources` and drop the others. The reads are made here
   * and not when a view asks, since a `$derived` never tracks the state that it creates.
   */
  #align(resources: readonly Resource[]): void {
    const ids = new Set(resources.map((r) => r.id));
    this.#queue = this.#queue.filter((id) => ids.has(id));
    let differs = false;
    for (const [id, read] of this.#usage) {
      if (ids.has(id)) continue;
      read.stop();
      this.#usage.delete(id);
      differs = true;
    }
    for (const id of ids) {
      if (this.#usage.has(id)) continue;
      this.#usage.set(id, usageRead());
      differs = true;
    }
    if (differs) this.#entries++;
  }

  #forget(phase: CatalogPhase): void {
    this.phase = phase;
    this.resources = [];
    this.access = null;
    this.error = null;
    this.#json = '';
    this.#align([]);
  }
}

export const sourceCatalog = new SourceCatalog();
