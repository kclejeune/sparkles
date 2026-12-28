import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import * as api from './api';
import type { CursorPlan, PlanNode } from './api';
import LivePlan from './components/LivePlan.svelte';
import PlanView from './components/PlanView.svelte';
import { LIVE_AFTER_MS, LiveRun } from './live-run.svelte';
import { flatten, misestimate } from './plan-pattern';
import { measuresOf, profileStatus } from './plan-pattern-profile';
import {
  applyProgress,
  cancelRunning,
  followProgress,
  livePlan,
  spokenProgress,
  type LiveProgress,
  type NodeProgress,
  type ProgressEvent,
} from './progress';

const operator = (name: string, estimatedRows = 100): PlanNode => ({
  operator: name,
  description: '',
  columns: [],
  sortedOn: [],
  estimatedRows,
  estimatedCost: 1,
  actualRows: -1,
  timeMs: 0,
  cached: false,
  children: [],
});
const cursor = (name: string, id: string, children: CursorPlan[] = []): CursorPlan => ({
  id,
  operator: operator(name),
  materializes: false,
  fullInputBeforeOutput: false,
  growingState: false,
  complete: false,
  children,
});
const PLAN = cursor('Project', '0', [cursor('Filter', '0.0', [cursor('IndexScan', '0.0.0')])]);

const node = (id: string, more: Partial<NodeProgress> = {}): NodeProgress => ({
  id,
  state: 'running',
  rows: 0,
  batches: 0,
  selfMs: 0,
  totalMs: 0,
  ...more,
});
const planned: ProgressEvent = {
  event: 'plan',
  data: { id: 'q', registration: 'r', plan: PLAN },
};
const first: ProgressEvent = {
  event: 'progress',
  data: {
    nodes: [
      node('0', { totalMs: 1000 }),
      node('0.0', { rows: 14, selfMs: 960, totalMs: 990, memoryPeakBytes: 2048 }),
      node('0.0.0', { rows: 2000, selfMs: 30, totalMs: 30, fraction: 0.25, overEstimate: 20 }),
    ],
    hotspots: [{ id: '0.0', operator: 'Filter', selfMs: 960, share: 0.96, hot: true }],
    rowsSent: 10,
    operatorMemoryBytes: 4096,
    elapsedMs: 1000,
  },
};
const ended = (outcome: 'ok' | 'cancelled'): ProgressEvent => ({
  event: 'end',
  data: {
    id: 'q',
    outcome,
    nodes: [
      node('0', { rows: 20 }),
      node('0.0', { rows: 20 }),
      node('0.0.0', { rows: 3000, state: 'done', spilledBytes: 512 }),
    ],
    hotspots: [],
    rowsSent: 20,
    elapsedMs: 1500,
    plan: PLAN,
  },
});
const run = (...events: ProgressEvent[]) =>
  events.reduce<LiveProgress | null>(applyProgress, null) as LiveProgress;

describe('applyProgress', () => {
  it('keeps the operators that an event does not name', () => {
    const p = run(planned, first, {
      event: 'progress',
      data: { ...first.data, nodes: [node('0.0', { rows: 15 })], rowsSent: 12 } as never,
    });
    expect(p.nodes.get('0.0')!.rows).toBe(15);
    expect(p.nodes.get('0.0.0')!.rows).toBe(2000);
    expect(p).toMatchObject({ rowsSent: 12, registration: 'r' });
    expect(p.outcome).toBeUndefined();
  });

  it('draws nothing before a plan and takes the plan of a late end', () => {
    expect(applyProgress(null, first)).toBeNull();
    const p = applyProgress(null, ended('ok'))!;
    expect(p.outcome).toBe('ok');
    expect(p.nodes.size).toBe(3);
    const never = { event: 'end', data: { ...ended('ok').data, plan: undefined } };
    expect(applyProgress(null, never as ProgressEvent)).toBeNull();
  });

  it('starts over with the plan of a stream that reconnected', () => {
    const p = run(planned, first, planned);
    expect(p.nodes.size).toBe(0);
    expect(p.rowsSent).toBe(10);
  });
});

describe('livePlan', () => {
  it('puts the counts where a finished plan has them, under the same ids', () => {
    const plan = livePlan(run(planned, first))!;
    expect(flatten(plan).map((o) => o.id)).toEqual(['0', '0.0', '0.0.0']);
    const [, filter, scan] = flatten(plan);
    expect(filter.node).toMatchObject({ actualRows: 14, timeMs: 990, complete: false });
    expect(filter.self).toBe(960);
    // rows still arriving are never called a misestimate by the rule for finished plans
    expect(misestimate(scan.node, true)).toBeNull();
    const memory = measuresOf(filter, true).find((m) => m.name === 'Memory')!;
    expect(memory.measured).toBe('2.0 KiB');
  });

  it('gives no count to an operator that has not run', () => {
    const plan = livePlan(
      run(planned, {
        event: 'progress',
        data: {
          ...first.data,
          nodes: [node('0', { state: 'waiting' }), node('0.0', { state: 'skipped' })],
        } as never,
      }),
    )!;
    expect(plan.actualRows).toBe(-1);
    expect(plan.children[0].skipped).toBeTruthy();
    expect(plan.children[0].children[0].actualRows).toBe(-1);
  });

  it('leaves a plan of an unknown format to the plan view', () => {
    const unknown = { ...planned, data: { ...planned.data, plan: { ...PLAN, planFormat: 9 } } };
    expect(livePlan(run(unknown as ProgressEvent, first))).toBeNull();
  });

  it('is labelled as running rather than stopped', () => {
    const plan = livePlan(run(planned, first))!;
    const status = (running: boolean) =>
      profileStatus(plan, flatten(plan), { executed: true, running }).label;
    expect(status(true)).toBe('Running');
    expect(status(false)).toBe('Partial');
  });
});

describe('the live tree', () => {
  it('shows states, counts, the hot operator and the scan position', () => {
    const { body } = render(LivePlan, {
      props: { progress: run(planned, first), elapsedMs: 1200, onstop() {}, onexplain() {} },
    });
    expect(body).toContain('1200 ms · 10 rows sent');
    expect(body).toContain('4.0 KiB memory');
    expect(body).toContain('takes 96% of the time so far');
    expect(body).toContain('20× its estimate');
    expect(body).toContain('25% of its range read');
    expect(body).toContain('Stop and explain');
    expect(body).toContain('Rows so far');
    // a count that is still growing carries no mark of a stopped query
    expect(body).not.toContain('Partial: counted until the query stopped');
  });

  it('keeps the last counts of a cancelled query as partial, without controls', () => {
    const { body } = render(LivePlan, {
      props: { progress: run(planned, first, ended('cancelled')), onstop() {} },
    });
    expect(body).toContain('Cancelled');
    expect(body).toContain('Partial: counted until the query stopped');
    expect(body).not.toContain('>Stop<');
  });

  it('leaves the tree of a finished plan as it was', () => {
    const { body } = render(PlanView, { props: { plan: { ...operator('Scan'), actualRows: 3 } } });
    expect(body).toContain('Actual rows');
    expect(body).not.toContain('data-state');
  });

  it('speaks only when the hot operator, its state or the query changes', () => {
    const p = run(planned, first);
    const later = applyProgress(p, {
      event: 'progress',
      data: { ...first.data, nodes: [node('0.0', { rows: 99 })] } as never,
    });
    expect(spokenProgress(p)).toContain('Filter 0.0 is running');
    expect(spokenProgress(later)).toBe(spokenProgress(p));
    expect(spokenProgress(run(planned, ended('cancelled')))).toBe('The query stopped.');
    expect(spokenProgress(null)).toBe('');
  });
});

const sse = (...events: ProgressEvent[]) =>
  new Response(
    events.map((e) => `event: ${e.event}\ndata: ${JSON.stringify(e.data)}\n\n`).join(''),
    { headers: { 'Content-Type': 'text/event-stream' } },
  );

/** Answers each request with the next of `answers`, and the last one from then on. */
function serve(...answers: (() => Response)[]) {
  const calls: { url: string; init: RequestInit }[] = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    calls.push({ url, init });
    return answers[Math.min(calls.length, answers.length) - 1]();
  });
  return calls;
}
const refusal = (status: number, code?: string) => () =>
  Response.json({ error: 'refused', code }, { status });

describe('followProgress', () => {
  afterEach(() => vi.unstubAllGlobals());
  const follow = async (signal = new AbortController().signal) => {
    const seen: string[] = [];
    const end = await followProgress('a/b', (e) => seen.push(e.event), signal, { retryMs: 1 });
    return { seen, end };
  };

  it('opens a dropped stream again under the same id', async () => {
    const calls = serve(
      () => sse(planned, first),
      () => {
        throw new TypeError('network');
      },
      refusal(503),
      () => sse(ended('ok')),
    );
    expect(await follow()).toEqual({ seen: ['plan', 'progress', 'end'], end: 'ended' });
    expect(calls.map((c) => c.url)).toEqual(Array(4).fill('/api/v1/server/queries/a%2Fb'));
    expect(new Headers(calls[0].init.headers).get('Accept')).toBe('text/event-stream');
  });

  it('takes a refusal as final', async () => {
    for (const [answer, end] of [
      [refusal(404), 'unavailable'],
      [refusal(409, 'no-progress'), 'unwatched'],
      [refusal(403, 'access-changed'), 'lost'],
      [() => Response.json({ id: 'a/b', state: 'running' }), 'unavailable'],
      [
        () =>
          new Response('event: error\ndata: {"error":"x","code":"access-changed"}\n\n', {
            headers: { 'Content-Type': 'text/event-stream' },
          }),
        'lost',
      ],
    ] as const) {
      const calls = serve(answer);
      expect((await follow()).end).toBe(end);
      expect(calls).toHaveLength(1);
    }
  });

  it('gives up the connection of an event it cannot read, and reconnects', async () => {
    const cancelled = vi.fn();
    let broken!: ReadableStream<Uint8Array>;
    const calls = serve(
      () => {
        broken = new ReadableStream({
          start: (c) => c.enqueue(new TextEncoder().encode('event: plan\ndata: {"id":\n\n')),
          cancel: cancelled,
        });
        return new Response(broken, { headers: { 'Content-Type': 'text/event-stream' } });
      },
      () => sse(planned, ended('ok')),
    );
    expect(await follow()).toEqual({ seen: ['plan', 'end'], end: 'ended' });
    expect(calls).toHaveLength(2);
    expect(cancelled).toHaveBeenCalledOnce();
    expect(broken.locked).toBe(false);
  });

  it('stops with its signal', async () => {
    const controller = new AbortController();
    serve(() => {
      controller.abort();
      return sse(planned);
    });
    expect(await follow(controller.signal)).toEqual({ seen: [], end: 'stopped' });
  });

  it('cancels one execution, and forgives a query that has ended', async () => {
    const calls = serve(refusal(404));
    await cancelRunning('a', 'r');
    expect(calls[0]).toMatchObject({
      url: '/api/v1/server/queries/a?registration=r',
      init: { method: 'DELETE' },
    });
    serve(refusal(403));
    await expect(cancelRunning('a')).rejects.toThrow('refused');
  });

  it('asks for progress only with an id of its own, and never for a download', async () => {
    const headers = { 'Content-Type': 'application/json' };
    const calls = serve(
      () => new Response('{"queryType":"SELECT","vars":[],"rows":[]}', { headers }),
    );
    const header = (i: number, name: string) => new Headers(calls[i].init.headers).get(name);
    let sent = '';
    await api.queryWithReplay('ds', 'ASK {}', {
      progress: true,
      onQueryId() {},
      onRequestId: (id) => (sent = id),
    });
    expect(header(0, 'Sparkles-Progress')).toBe('true');
    expect(header(0, 'X-Request-Id')).toBe(sent);
    await api.queryWithReplay('ds', 'ASK {}', { progress: true });
    expect(header(1, 'Sparkles-Progress')).toBeNull();
    await api.queryWithReplay('ds', 'ASK {}', { onQueryId() {} });
    expect(header(2, 'Sparkles-Progress')).toBeNull();
  });
});

describe('LiveRun', () => {
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('opens no stream for a query that ends within a second', async () => {
    const calls = serve(() => sse(planned));
    const live = new LiveRun('ASK {}');
    live.follow('q');
    await vi.advanceTimersByTimeAsync(LIVE_AFTER_MS - 1);
    live.close();
    await vi.advanceTimersByTimeAsync(LIVE_AFTER_MS);
    expect(calls).toHaveLength(0);
    expect(live.plan).toBeNull();
  });

  it('cancels by id and registration, and keeps the last counts', async () => {
    let send!: (e: ProgressEvent) => void;
    const calls: string[] = [];
    vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
      calls.push(`${init.method ?? 'GET'} ${url}`);
      if (init.method === 'DELETE') {
        send(ended('cancelled'));
        return Response.json({}, { status: 202 });
      }
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          send = (e) =>
            c.enqueue(
              new TextEncoder().encode(`event: ${e.event}\ndata: ${JSON.stringify(e.data)}\n\n`),
            );
          send(planned);
          send(first);
        },
      });
      setTimeout(() => {}, 0);
      return new Response(body, { headers: { 'Content-Type': 'text/event-stream' } });
    });
    const live = new LiveRun('ASK {}');
    live.follow('q');
    await vi.advanceTimersByTimeAsync(LIVE_AFTER_MS + 10);
    expect(live.plan?.children[0].actualRows).toBe(14);
    const stopped = live.stop('explain');
    void live.stop('stop');
    await vi.advanceTimersByTimeAsync(2000);
    await stopped;
    live.close();
    expect(calls).toEqual([
      'GET /api/v1/server/queries/q',
      'DELETE /api/v1/server/queries/q?registration=r',
    ]);
    expect(live.stopping).toBe('explain');
    expect(live.progress?.outcome).toBe('cancelled');
    expect(live.plan?.children[0].actualRows).toBe(20);
  });

  /** A query whose stream stays open, and whose cancellation answers with `cancelled`. */
  async function running(cancelled: () => Promise<Response>) {
    let controller!: ReadableStreamDefaultController<Uint8Array>;
    const send = (e: ProgressEvent) =>
      controller.enqueue(
        new TextEncoder().encode(`event: ${e.event}\ndata: ${JSON.stringify(e.data)}\n\n`),
      );
    vi.stubGlobal('fetch', async (_: string, init: RequestInit = {}) => {
      if (init.method === 'DELETE') return cancelled();
      const body = new ReadableStream<Uint8Array>({ start: (c) => void (controller = c) });
      send(planned);
      send(first);
      return new Response(body, { headers: { 'Content-Type': 'text/event-stream' } });
    });
    const live = new LiveRun('ASK {}');
    live.follow('q');
    await vi.advanceTimersByTimeAsync(LIVE_AFTER_MS + 10);
    return { live, send };
  }

  it('settles with the last counts when the response fails before them', async () => {
    const { live, send } = await running(async () => Response.json({}, { status: 202 }));
    const stopped = live.stop('stop');
    let settled = false;
    // what the page does as soon as the query's own response fails
    const failed = live.settled.then(() => {
      settled = true;
      live.close();
    });
    await vi.advanceTimersByTimeAsync(300);
    expect(settled).toBe(false);
    expect(live.progress?.outcome).toBeUndefined();
    send(ended('cancelled'));
    await vi.advanceTimersByTimeAsync(1);
    await Promise.all([stopped, failed]);
    expect(live.progress?.outcome).toBe('cancelled');
    expect(live.plan?.children[0].actualRows).toBe(20);
  });

  it('still waits for the last counts when the cancellation is refused', async () => {
    const { live, send } = await running(async () => Response.json({}, { status: 500 }));
    // the caller gives up the request at once, which cancels the query too
    await live.stop('stop');
    let settled = false;
    void live.settled.then(() => (settled = true));
    await vi.advanceTimersByTimeAsync(500);
    expect(settled).toBe(false);
    send(ended('cancelled'));
    await vi.advanceTimersByTimeAsync(1);
    expect(settled).toBe(true);
    expect(live.progress?.outcome).toBe('cancelled');
    live.close();
  });

  it('settles after a second when no last counts come', async () => {
    const { live } = await running(async () => Response.json({}, { status: 202 }));
    void live.stop('stop');
    let settled = false;
    void live.settled.then(() => (settled = true));
    await vi.advanceTimersByTimeAsync(999);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(2);
    expect(settled).toBe(true);
    live.close();
  });

  it('stops within a second when the cancellation hangs', async () => {
    vi.stubGlobal('fetch', (_: string, init: RequestInit = {}) =>
      init.method === 'DELETE' ? new Promise(() => {}) : Promise.resolve(sse(planned, first)),
    );
    const live = new LiveRun(null);
    live.follow('q');
    await vi.advanceTimersByTimeAsync(LIVE_AFTER_MS + 10);
    let done = false;
    void live.stop('stop').then(() => (done = true));
    await vi.advanceTimersByTimeAsync(1001);
    expect(done).toBe(true);
    live.close();
  });
});
