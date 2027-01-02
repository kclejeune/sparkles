import type { PollRetry } from '../poll';
import { enc, json } from './client';

export type TaskKind =
  | 'compact'
  | 'backup'
  | 'reason'
  | 'load'
  | 'clone'
  | 'export'
  | 'text-rebuild'
  | 'geo-index'
  | 'vector-index'
  | 'backup-create'
  | 'backup-restore'
  | 'backup-copy'
  | 'backup-verify'
  | 'backup-gc'
  | 'graphrag'
  | 'backup-policy'
  | 'vector-projection'
  | 'view-build'
  | 'algo-run'
  | 'algo-view'
  | 'backfill'
  | 'introduced'
  | 'source-load'
  | 'source-check'
  | 'source-fetch'
  | 'source-mirror'
  | 'source-pin';
/** `queued`: waiting for a task slot; `cancelled`: stopped by `POST /api/v1/server/tasks/{id}/cancel`. */
export type TaskState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';
export type Task = {
  id: string;
  kind: TaskKind;
  /** The dataset the task works on; `""` for server-scoped tasks (repository verify, GC, policy runs). */
  dataset: string;
  /** The dataset a task creates (clone, restore), or the backup, repository or policy it works on. */
  target?: string;
  state: TaskState;
  startedAt: string;
  finishedAt?: string;
  message?: string;
  progress?: number;
  /** The step a running task is in, such as `indexing` or `uploading`. */
  phase?: string;
  /** The predicted time to the end of a running task, absent while there is none. */
  estimatedRemainingMs?: number;
  /** `POST /api/v1/server/tasks/{id}/cancel` may stop it; absent on servers that predate cancellation. */
  cancellable?: boolean;
  /** What a running load reads (`files`, `fileCount`, `filesDone`), or the typed result of a finished task (a backup summary, verify or GC report, policy run). */
  detail?: unknown;
};

export async function listTasks(retry?: PollRetry): Promise<Task[]> {
  const body = await json<Task[] | { tasks: Task[] }>('/api/v1/server/tasks', { retry });
  return Array.isArray(body) ? body : (body?.tasks ?? []);
}

export const getTask = (id: string, signal?: AbortSignal) =>
  json<Task>(`/api/v1/server/tasks/${enc(id)}`, { signal });

/** `POST /api/v1/server/tasks/{id}/cancel`: stop a cancellable task. */
export const cancelTask = (id: string) =>
  json<unknown>(`/api/v1/server/tasks/${enc(id)}/cancel`, { method: 'POST' });
