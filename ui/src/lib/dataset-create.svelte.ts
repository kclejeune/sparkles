import { createContext } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import { app } from './app.svelte';
import { callerSessionKey } from './auth';
import { auth } from './auth.svelte';

type UnknownCreate = { kind: 'unknown'; message: string; requestId?: string };
export type DatasetCreateOutcome = UnknownCreate | { kind: 'confirmed' };

/** Name guards, each with the dataset list refreshes that had begun when it was recorded. */
export class DatasetCreateRecovery extends SvelteMap<string, DatasetCreateOutcome> {
  #recorded = new Map<string, number>();

  override set(name: string, outcome: DatasetCreateOutcome): this {
    this.#recorded.set(name, app.datasetRequests);
    return super.set(name, outcome);
  }

  /**
   * Drop the guards of listed names. A list that was requested before a guard was recorded
   * may show an earlier dataset of that name, so it settles nothing.
   */
  retire(names: string[], request: number): void {
    for (const name of names)
      if (this.has(name) && request > (this.#recorded.get(name) ?? 0)) this.delete(name);
  }
}

const [useDatasetCreateRecovery, setDatasetCreateRecovery] =
  createContext<() => DatasetCreateRecovery | null>();
export { useDatasetCreateRecovery };

/** Keep name guards across dialog and route changes for this document's current administrator. */
export function provideDatasetCreateRecovery() {
  const session = $derived.by(() => {
    const who = auth.who;
    if (!who || !auth.hasServer('server-admin')) return null;
    return callerSessionKey(who);
  });
  const recovery = $derived(session ? new DatasetCreateRecovery() : null);
  setDatasetCreateRecovery(() => recovery);
  $effect(() => {
    if (!recovery?.size) return;
    recovery.retire(
      app.datasets.map((d) => d.name),
      app.datasetsRequest,
    );
  });
}
