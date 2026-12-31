import type { PollRetry } from '../poll';
import { enc, json, workspaceRead } from './client';
import type { Task } from './tasks';

export type TextState = 'ready' | 'stale' | 'rebuilding' | 'failed';

export type TextConfig = {
  /** Default "all". */
  predicates?: 'all' | string[];
  graphs?: { include?: 'all' | string[]; exclude?: string[] };
  maxTextBytes?: number;
  maxHits?: number;
};

export type TextStatus = {
  enabled: true;
  state: TextState;
  docs: number;
  /** The commit the index reflects; ready when equal to `storeSeq`. */
  seq: number;
  storeSeq: number;
  epoch: number;
  diskBytes: number;
  segments: number;
  config: TextConfig;
  formatVersion: number;
  lastRebuild?: { at: string; ms: number; docs: number };
  /** What went wrong: `index-failed`. */
  code?: string;
  message?: string;
};

/**
 * `GET /api/v1/datasets/{ds}/indexes/text`: the index status, or null when full-text search is disabled for
 * the dataset. Throws an ApiError with status 501 on servers built without it.
 */
export async function textStatus(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<TextStatus | null> {
  const body = await json<TextStatus | { enabled: false }>(
    `/api/v1/datasets/${enc(ds)}/indexes/text`,
    {
      ...workspaceRead(signal),
      retry,
      cache: 'no-store',
    },
  );
  return body && body.enabled ? body : null;
}

/** Enable or reconfigure full-text search; the index is built by the returned task. */
export const enableText = (ds: string, config: TextConfig = {}) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/text`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(config),
  });

/** Disable full-text search and delete the index. */
export const disableText = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/indexes/text`, { method: 'DELETE' });

/** Rebuild the index from the current data (`409` while a rebuild runs). */
export const rebuildText = (ds: string) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/text/rebuild`, { method: 'POST' });
