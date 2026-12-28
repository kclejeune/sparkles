// The live progress of a running query (spec U04 §3.2): the events of
// `GET /$/running/{id}`, the state they add up to, and the plan tree that state draws.
// The operators have the ids of the executed plan, so the live tree becomes the final one.

import {
  ApiError,
  planFormatProblem,
  planOf,
  request,
  workspaceRead,
  type CursorPlan,
  type PlanNode,
} from './api';
import { readEvents } from './ask-api';
import { fmtInt } from './format';

const enc = encodeURIComponent;

export type NodeState = 'waiting' | 'running' | 'done' | 'skipped';

/** What one operator has done so far (`OperatorProgress` of the API). */
export type NodeProgress = {
  /** The path in the plan, such as `0.1.2`. */
  id: string;
  state: NodeState;
  rows: number;
  batches: number;
  startedMs?: number;
  selfMs: number;
  totalMs: number;
  cpuMs?: number;
  // absent for a caller whose view hides graphs
  memoryBytes?: number;
  memoryPeakBytes?: number;
  spilledBytes?: number;
  /** How much of its index range a scan has read, from 0 to 1. */
  fraction?: number;
  /** The rows over the estimate, once that is ten or more. */
  overEstimate?: number;
};

export type Hotspot = {
  id: string;
  operator: string;
  selfMs: number;
  share: number;
  /** It took over half of the time so far, which at most one operator does. */
  hot: boolean;
};

export type ProgressOutcome = 'ok' | 'cancelled' | 'timeout' | 'budget' | 'error';

type Counts = {
  nodes: NodeProgress[];
  hotspots: Hotspot[];
  rowsSent: number;
  /** What the operators hold, which is part of the memory of the whole query. */
  operatorMemoryBytes?: number;
  spilledBytes?: number;
  elapsedMs: number;
};

export type ProgressEvent =
  | {
      event: 'plan';
      data: { id: string; registration: string; plan: PlanNode | CursorPlan };
    }
  | { event: 'progress'; data: Counts }
  | {
      event: 'end';
      data: Counts & {
        id: string;
        outcome: ProgressOutcome;
        /** Absent when the query was never planned. */
        plan?: PlanNode | CursorPlan;
      };
    };

/** The state of one query, as far as its events told it. */
export type LiveProgress = Omit<Counts, 'nodes'> & {
  id: string;
  /** Names this execution, for its cancellation. A stream opened after the end has none. */
  registration?: string;
  plan: PlanNode | CursorPlan;
  nodes: ReadonlyMap<string, NodeProgress>;
  /** Absent while the query runs. */
  outcome?: ProgressOutcome;
};

/**
 * The state after an event. A `progress` event names only the operators that changed, and
 * an `end` event names them all. Null until a plan has arrived, since counts without a
 * tree cannot be drawn.
 */
export function applyProgress(
  prev: LiveProgress | null,
  { event, data }: ProgressEvent,
): LiveProgress | null {
  if (event === 'plan') {
    // a stream that reconnects sends the plan again, and every count after it
    return {
      id: data.id,
      registration: data.registration,
      plan: data.plan,
      nodes: new Map(),
      hotspots: [],
      rowsSent: prev?.rowsSent ?? 0,
      elapsedMs: prev?.elapsedMs ?? 0,
    };
  }
  const plan = event === 'end' ? (data.plan ?? prev?.plan) : prev?.plan;
  if (!plan) return null;
  const nodes = new Map(event === 'end' ? [] : prev?.nodes);
  for (const n of data.nodes) nodes.set(n.id, n);
  return {
    id: event === 'end' ? data.id : prev!.id,
    registration: prev?.registration,
    plan,
    nodes,
    hotspots: data.hotspots,
    rowsSent: data.rowsSent,
    operatorMemoryBytes: data.operatorMemoryBytes,
    spilledBytes: data.spilledBytes,
    elapsedMs: data.elapsedMs,
    ...(event === 'end' ? { outcome: data.outcome } : {}),
  };
}

/**
 * The plan with the counts so far in the members a finished plan has them in, so that the
 * tree, the flame view, the pattern and the explanation read a live plan as any other. An
 * operator that has not ended is incomplete, which marks its count as partial. Null for a
 * plan in a format this client does not know.
 */
export function livePlan(p: LiveProgress): PlanNode | null {
  if (planFormatProblem(p.plan)) return null;
  const fill = (n: PlanNode): PlanNode => {
    const at = p.nodes.get(n.id!);
    const ran = at && (at.state === 'running' || at.state === 'done');
    const counters = {
      ...n.counters,
      ...(at?.memoryPeakBytes ? { peakBytes: at.memoryPeakBytes } : {}),
      ...(at?.spilledBytes ? { spilledBytes: at.spilledBytes } : {}),
    };
    return {
      ...n,
      actualRows: ran ? at.rows : -1,
      timeMs: at?.totalMs ?? 0,
      complete: at?.state === 'done',
      skipped: at?.state === 'skipped' ? (n.skipped ?? 'The query did not need it') : undefined,
      counters: Object.keys(counters).length ? counters : undefined,
      children: n.children.map(fill),
    };
  };
  return fill(planOf(p.plan));
}

/** The operator that took over half of the time so far, if one did. */
export const hotOperator = (p: LiveProgress): Hotspot | null =>
  p.hotspots.find((h) => h.hot) ?? null;

export const hotText = (h: Hotspot) => `takes ${Math.round(h.share * 100)}% of the time so far`;

export const overText = (ratio: number) => `${fmtInt(ratio)}× its estimate`;

/**
 * What a screen reader hears while the query runs. It names no number, so that it changes
 * only with the hot operator, that operator's state and the end of the query.
 */
export function spokenProgress(p: LiveProgress | null): string {
  if (!p) return '';
  if (p.outcome) return p.outcome === 'ok' ? 'The query ended.' : 'The query stopped.';
  const h = hotOperator(p);
  if (!h) return '';
  return `${h.operator} ${h.id} is ${p.nodes.get(h.id)?.state ?? 'running'} and takes most of the time.`;
}

/**
 * How a stream ended:
 * - `ended`: with the query.
 * - `lost`: the caller may no longer read what the query could when it was sent.
 * - `unwatched`: the query was sent without `Sparkles-Progress: true`.
 * - `unavailable`: the server knows no such query or no such stream.
 * - `stopped`: by the signal.
 */
export type FollowEnd = 'ended' | 'lost' | 'unwatched' | 'unavailable' | 'stopped';

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((done) => {
    if (signal.aborted) return done();
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', finish);
      done();
    };
    const timer = setTimeout(finish, ms);
    signal.addEventListener('abort', finish);
  });
}

/**
 * Follow the query `id` until it ends. A stream that drops is opened again under the same
 * id, and a refusal is final. The server waits a few seconds for a query that has not
 * arrived, so the caller need not know that it has.
 */
export async function followProgress(
  id: string,
  on: (e: ProgressEvent) => void,
  signal: AbortSignal,
  { registration, retryMs = 250 }: { registration?: string; retryMs?: number } = {},
): Promise<FollowEnd> {
  const path =
    `/api/v1/server/queries/${enc(id)}` +
    (registration ? `?registration=${enc(registration)}` : '');
  let delay = retryMs;
  while (!signal.aborted) {
    let end: FollowEnd | undefined;
    try {
      const res = await request(path, {
        headers: { Accept: 'text/event-stream' },
        cache: 'no-store',
        ...workspaceRead(signal),
      });
      // a server without progress answers this route with JSON
      if (!res.headers.get('Content-Type')?.includes('text/event-stream')) {
        void res.body?.cancel();
        return 'unavailable';
      }
      await readEvents(res, (event, data) => {
        if (signal.aborted) return false;
        if (event === 'error') end = 'lost';
        else if (event === 'plan' || event === 'progress' || event === 'end') {
          on({ event, data: JSON.parse(data) } as ProgressEvent);
          delay = retryMs;
          if (event === 'end') end = 'ended';
        }
        return !end;
      });
      if (end) return end;
    } catch (e) {
      if (signal.aborted) break;
      if (e instanceof ApiError && e.code === 'no-progress') return 'unwatched';
      if (e instanceof ApiError && e.code === 'access-changed') return 'lost';
      if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 429)
        return 'unavailable';
    }
    await sleep(delay, signal);
    delay = Math.min(delay * 2, 4000);
  }
  return 'stopped';
}

/** Cancel a query by id. One that has ended already is no error. */
export async function cancelRunning(id: string, registration?: string): Promise<void> {
  try {
    await request(
      `/api/v1/server/queries/${enc(id)}` +
        (registration ? `?registration=${enc(registration)}` : ''),
      { method: 'DELETE' },
    );
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404)) throw e;
  }
}

/** The error body that tells the explanation of a stopped query that its counts are partial. */
export const stoppedError = (p: LiveProgress): Record<string, unknown> => ({
  error: 'the query was cancelled',
  code: 'cancelled',
  elapsedMs: p.elapsedMs,
});
