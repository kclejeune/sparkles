import { ApiError, json } from './api';

export type View = {
  name: string;
  state: string;
  /** Of a failed view: `view-failed`, and what it means. */
  code?: string;
  error?: string;
  definition: { query?: string; storedQuery?: string };
  commit?: number;
  rows?: number;
  stateBytes?: number;
  /** the named graph that a `graph` view writes */
  outputGraph?: string;
};

export async function listViews(root: string, signal: AbortSignal) {
  return (await json<{ views: View[] }>(root, { signal, cache: 'no-store' })).views;
}

/** PUT also replaces a definition. Only a fresh, explicit view-not-found permits creation. */
export async function createView(root: string, name: string, query: string, signal: AbortSignal) {
  const path = root + '/' + encodeURIComponent(name);
  try {
    await json<View>(path, { signal, cache: 'no-store', redirect: 'error' });
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404 && e.code === 'view-not-found')) throw e;
    return json<View>(path, {
      method: 'PUT',
      redirect: 'error',
      signal,
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ query }),
    });
  }
  throw new Error(
    'A view named ' + name + ' already exists. Refresh views or choose another name.',
  );
}

// C26 scopes keys by dataset, principal and operation. Each retry produces a new run ID.
export function retryKey(runId: string) {
  return 'ui-retry/' + runId;
}
