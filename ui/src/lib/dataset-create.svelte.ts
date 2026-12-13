import { createContext } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import { app } from './app.svelte';
import { callerSessionKey } from './auth';
import { auth } from './auth.svelte';

type UnknownCreate = { kind: 'unknown'; message: string; requestId?: string };
export type DatasetCreateOutcome = UnknownCreate | { kind: 'confirmed' };
export type DatasetCreateRecovery = SvelteMap<string, DatasetCreateOutcome>;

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
  const recovery = $derived(session ? new SvelteMap<string, DatasetCreateOutcome>() : null);
  setDatasetCreateRecovery(() => recovery);
  $effect(() => {
    if (!recovery?.size) return;
    for (const { name } of app.datasets) recovery.delete(name);
  });
}
