// Randomized interleavings of the UI's streams and overlapping reads: the Ask thread, the
// change feed, an open citation chain and a co-editing room. The test holds every answer and
// decides when, in which order and whether it arrives, also after it was given up.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test, vi } from 'vitest';
import * as api from './api';
import * as askApi from './ask-api';
import { askThread } from './ask-thread.svelte';
import { reply, simOptions } from './auth-sim';
import { followCommits } from './changes-feed';
import { CitationTrace } from './citation-trace.svelte';
import type { CitationRequest } from './citations';
import { startCoeditRoom, type CoeditEvent, type CoeditPresenceResponse } from './coedit';

const AT = '2026-01-01T00:00:00Z';
/** Run every task that needs no further answer. */
const settle = async () => {
  for (let i = 0; i < 6; i++) await new Promise((resolve) => setImmediate(resolve));
};

beforeAll(() => {
  // no request waits for the caller
  api.setAuthHooks({ csrf: () => 'token' });
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
    now: Date.parse(AT),
  });
});
afterAll(() => {
  vi.useRealTimers();
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

/** An answer that streams server-sent events as the test sends them. */
function eventStream(signal: AbortSignal | null | undefined, honorsAbort: boolean) {
  const opened = Promise.withResolvers<Response>();
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let over = false;
  const body = new ReadableStream<Uint8Array>({
    start: (c) => void (controller = c),
    cancel: () => void (over = true),
  });
  const close = (how: () => void) => {
    if (!over) how();
    over = true;
  };
  if (honorsAbort)
    signal?.addEventListener('abort', () => {
      opened.reject(signal.reason);
      close(() => controller.error(signal.reason));
    });
  const send = (bytes: Uint8Array) => {
    opened.resolve(new Response(body, { headers: { 'Content-Type': 'text/event-stream' } }));
    if (!over) controller.enqueue(bytes);
  };
  return {
    response: opened.promise,
    send,
    event: (event: string, data: unknown) =>
      send(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`)),
    refuse: (status: number) => {
      opened.resolve(reply({ error: `refused` }, status));
      close(() => controller.close());
    },
    end: () => {
      send(new Uint8Array());
      close(() => controller.close());
    },
    fail: () => {
      send(new Uint8Array());
      close(() => controller.error(new TypeError('connection lost')));
    },
  };
}

// --- the Ask thread ---------------------------------------------------------------------------

describe('the Ask thread', () => {
  type Stream = ReturnType<typeof eventStream> & { id: number; owner: string };
  type Read = { owner: string; answer: (ok: boolean) => void };
  let streams: Stream[] = [];
  let reads: Read[] = [];
  let faults: string[] = [];
  let honorsAbort = true;
  let asked = 0;
  let who = { ds: 'wiki', by: 'alice' };
  const owner = () => `${who.ds}-${who.by}`;

  function fetch(path: string, init: RequestInit = {}): Promise<Response> {
    const url = new URL(path, 'http://localhost');
    const { signal } = init;
    // a request given up before it went out is never sent
    if (signal?.aborted) return Promise.reject(signal.reason);
    const from = owner();
    if (url.pathname.endsWith('/ai/asks') && init.method === 'POST') {
      const body = JSON.parse(String(init.body)) as askApi.AskRequest;
      for (const text of [
        body.question,
        body.thread ?? '',
        ...(body.context ?? []).map((c) => c.question),
      ])
        if (text && !text.endsWith(from)) faults.push(`${text} asked for ${from}`);
      const stream = { ...eventStream(signal, honorsAbort), id: asked, owner: from };
      streams.push(stream);
      return stream.response;
    }
    const { promise, resolve } = Promise.withResolvers<Response>();
    const thread = url.searchParams.get('thread');
    const id = url.searchParams.get('id');
    for (const text of [thread, id])
      if (text && !text.endsWith(from)) faults.push(`${init.method} ${text} for ${from}`);
    const answer = () => {
      if (init.method === 'DELETE') return reply(null, 204);
      if (url.pathname.endsWith('/settings/assistant'))
        return reply({ status: { ask: true, summary: true, historyDays: 7 } });
      const record = { at: AT, result: 'answered', outcome: 'none' };
      const threads = thread ? [thread] : [`old1-${from}`, `old2-${from}`];
      return reply({
        asks: threads.map((t) => ({ ...record, id: `${t}`, thread: t, question: `of ${t}` })),
      });
    };
    reads.push({
      owner: from,
      answer: (ok) => resolve(ok ? answer() : reply({ error: 'down' }, 500)),
    });
    return promise;
  }

  async function start(honors = true) {
    streams = [];
    reads = [];
    faults = [];
    honorsAbort = honors;
    vi.stubGlobal('fetch', fetch);
    void askThread.setDataset(null, null);
    sessionStorage.clear();
    who = { ds: 'wiki', by: 'alice' };
    void askThread.setDataset('wiki', 'alice');
    await settle();
    for (const r of reads.splice(0)) r.answer(true);
    await settle();
  }

  type Action =
    | { do: 'ask' | 'stop' | 'new' | 'dataset' | 'caller' | 'delete' | 'history' }
    | { do: 'retry' | 'reopen'; nth: number }
    | { do: 'read'; back: number; ok: boolean }
    | {
        do: 'stream';
        back: number;
        send: 'part' | 'done' | 'error' | 'end' | 'fail' | 'refuse' | 'bad';
      };
  const back = gen.frequency([
    [3, gen.constant(0)],
    [1, gen.int(1, 3)],
  ]);
  const actions = gen.array(
    gen.frequency([
      [6, gen.constant({ do: 'ask' })],
      [2, gen.constant({ do: 'stop' })],
      [1, gen.constant({ do: 'new' })],
      [1, gen.constant({ do: 'dataset' })],
      [1, gen.constant({ do: 'caller' })],
      [1, gen.constant({ do: 'delete' })],
      [1, gen.constant({ do: 'history' })],
      [2, gen.record({ do: gen.constant('retry'), nth: gen.int(0, 2) })],
      [1, gen.record({ do: gen.constant('reopen'), nth: gen.int(1, 2) })],
      [3, gen.record({ do: gen.constant('read'), back, ok: gen.bool(0.85) })],
      [
        10,
        gen.record({
          do: gen.constant('stream'),
          back,
          send: gen.constantFrom('part', 'part', 'done', 'error', 'end', 'fail', 'refuse', 'bad'),
        }),
      ],
    ] as [number, ReturnType<typeof gen.constant<Action>>][]),
    { minLength: 1, maxLength: 40 },
  );

  async function step(action: Action) {
    switch (action.do) {
      case 'ask':
        asked++;
        void askThread.ask(`q${asked} ${owner()}`);
        break;
      case 'retry': {
        const turn = askThread.thread.turns[action.nth];
        if (!turn) break;
        asked++;
        void askThread.ask(`q${asked} ${owner()}`, { retry: turn });
        break;
      }
      case 'stop':
        askThread.stop();
        break;
      case 'new':
        askThread.newThread();
        break;
      case 'dataset':
      case 'caller':
        if (action.do === 'dataset') who = { ...who, ds: who.ds === 'wiki' ? 'notes' : 'wiki' };
        else who = { ...who, by: who.by === 'alice' ? 'bob' : 'alice' };
        void askThread.setDataset(who.ds, who.by);
        break;
      case 'delete':
        if (askThread.thread.id) void askThread.deleteThread(askThread.thread.id).catch(() => {});
        break;
      case 'history':
        void askThread.loadHistory();
        break;
      case 'reopen':
        void askThread.reopen(`old${action.nth}-${owner()}`).catch(() => {});
        break;
      case 'read':
        if (reads.length)
          reads.splice(reads.length - 1 - (action.back % reads.length), 1)[0].answer(action.ok);
        break;
      case 'stream': {
        const s = streams[streams.length - 1 - (action.back % streams.length)];
        if (!s) break;
        if (action.send === 'part') s.event('summary', { text: `part of q${s.id}`, citations: [] });
        else if (action.send === 'error') s.event('error', { code: 'timeout', message: 'late' });
        else if (action.send === 'bad') s.send(new TextEncoder().encode('data: {\n\n'));
        else if (action.send === 'refuse') s.refuse(500);
        else if (action.send === 'end') s.end();
        else if (action.send === 'fail') s.fail();
        else {
          const ids = { askId: `a${s.id}-${s.owner}`, threadId: `t${s.id}-${s.owner}` };
          s.event('usage', { ...ids, outcome: 'answered', steps: [] });
          s.end();
        }
      }
    }
    await settle();
  }

  /** The stopped turns as they were when they stopped. */
  let stopped = new Map<string, string>();
  function check() {
    expect(faults).toEqual([]);
    const { turns } = askThread.thread;
    const running = turns.filter((t) => t.status === 'running');
    expect(running.length, 'running turns').toBeLessThanOrEqual(1);
    const text = JSON.stringify([askThread.thread, askThread.history]);
    for (const other of ['wiki-alice', 'wiki-bob', 'notes-alice', 'notes-bob'])
      if (other !== owner()) expect(text, `the thread of ${owner()}`).not.toContain(other);
    for (const t of turns) {
      if (t.status !== 'running') expect(t.step, 'the step of a turn that ended').toBeUndefined();
      const own = t.question.match(/^q\d+/)?.[0];
      for (const [, part] of JSON.stringify(t).matchAll(/part of (q\d+)/g))
        expect(part, `an answer to ${own}`).toBe(own);
      if (t.status !== 'stopped') continue;
      const now = JSON.stringify(t);
      const before = stopped.get(t.key);
      if (before) expect(now, 'a stopped turn').toBe(before);
      stopped.set(t.key, now);
    }
    for (let i = 0; i < sessionStorage.length; i++) {
      const key = sessionStorage.key(i)!;
      const [by, ds] = JSON.parse(key.slice(key.indexOf('['))) as string[];
      for (const [name] of sessionStorage.getItem(key)!.matchAll(/(wiki|notes)-(alice|bob)/g))
        expect(name, 'what is stored').toBe(`${ds}-${by}`);
    }
  }

  propTest(
    'keeps every answer in its own turn, thread, dataset and caller',
    { ...simOptions, maxRuns: 150 },
    property(actions, gen.bool(0.5), async (sequence, honors, cx) => {
      await start(honors);
      stopped = new Map();
      for (const action of sequence) {
        await step(action);
        check();
      }
      if (stopped.size) cx.collect('stopped');
      askThread.stop();
      for (const s of streams) s.end();
      for (const r of reads.splice(0)) r.answer(true);
      await settle();
      check();
      expect(askThread.running).toBe(false);
    }).cover('stopped', 5),
  );

  test.each(['refuse', 'fail', 'bad'] as const)(
    'a stopped turn shows no failure when its stream ends with “%s”',
    async (send) => {
      await start(false);
      await step({ do: 'ask' });
      askThread.stop();
      await step({ do: 'stream', back: 0, send });
      expect(askThread.thread.turns.map((t) => [t.status, t.failure])).toEqual([
        ['stopped', undefined],
      ]);
      // a turn that nobody stopped does show it
      await step({ do: 'ask' });
      await step({ do: 'stream', back: 0, send });
      const last = askThread.thread.turns.at(-1);
      expect(last?.status).toBe('failed');
      expect(last?.failure).toBeTruthy();
    },
  );
});

// --- the change feed --------------------------------------------------------------------------

describe('the change feed', () => {
  const text = (seqs: number[], newline: string) =>
    [
      ': open',
      '',
      ...seqs.flatMap((seq) => [
        'event: commit',
        `data: ${JSON.stringify({ commit: { seq, message: `größer ${seq}` } })}`,
        '',
        'event: commit',
        'data: not json',
        '',
        'event: other',
        `data: {"seq":${seq + 1000}}`,
        '',
      ]),
    ]
      .map((line) => line + newline)
      .join('');

  propTest(
    'delivers each commit once and in order, however it is cut, and none after a stop',
    { ...simOptions, maxRuns: 150 },
    property(
      gen.int(1, 6),
      gen.array(gen.int(1, 90), { minLength: 1, maxLength: 12 }),
      gen.constantFrom('\n', '\r\n', '\r'),
      gen.option(gen.int(1, 6)),
      async (count, cuts, newline, stopAfter) => {
        const seqs = Array.from({ length: count }, (_, i) => i + 8);
        const ctl = new AbortController();
        const stream = eventStream(ctl.signal, false);
        vi.stubGlobal('fetch', () => stream.response);
        const seen: number[] = [];
        const following = followCommits(
          'wiki',
          7,
          (c) => {
            seen.push(c.seq);
            expect(c.message).toBe(`größer ${c.seq}`);
            if (seen.length === stopAfter) ctl.abort();
          },
          ctl.signal,
        );
        const bytes = new TextEncoder().encode(text(seqs, newline));
        for (let at = 0, i = 0; at < bytes.length; i++) {
          const size = cuts[i % cuts.length];
          stream.send(bytes.slice(at, (at += size)));
          if (i % 3 === 0) await settle();
        }
        stream.end();
        const expected = seqs.slice(0, stopAfter ?? undefined);
        expect(await following).toBe(expected.at(-1));
        expect(seen).toEqual(expected);
      },
    ),
  );

  test('a line end that is cut in two ends one line', async () => {
    const parser = new askApi.SseParser();
    const events = ['event: commit\r', '\ndata: 1\r', '\n\r', '\n'].flatMap((t) => parser.push(t));
    expect(events).toEqual([{ event: 'commit', data: '1' }]);
  });

  test('the commits that arrived together with the one that stopped it are not delivered', async () => {
    const ctl = new AbortController();
    const stream = eventStream(ctl.signal, false);
    vi.stubGlobal('fetch', () => stream.response);
    const seen: number[] = [];
    const on = (c: { seq: number }) => {
      seen.push(c.seq);
      ctl.abort();
    };
    const following = followCommits('wiki', 7, on, ctl.signal);
    stream.send(new TextEncoder().encode(text([8, 9, 10], '\n')));
    expect(await following).toBe(8);
    expect(seen).toEqual([8]);
  });
});

// --- an open citation chain -------------------------------------------------------------------

describe('an open citation chain', () => {
  type Held = { answer: (ok: boolean) => void; signal?: AbortSignal; of: number };
  let held: Held[] = [];
  let honorsAbort = true;
  let trace: CitationTrace;
  beforeEach(() => (trace = new CitationTrace()));

  /** Hold a read. The number of its request is in the dataset's name. */
  function hold<T>(ds: string, signal: AbortSignal | undefined, answer: (of: number) => T) {
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    const of = Number(ds.match(/\d+/)?.[0]);
    held.push({
      of,
      signal,
      answer: (ok) => (ok ? resolve(answer(of)) : reject(new api.ApiError(500, `down ${of}`))),
    });
    if (honorsAbort) signal?.addEventListener('abort', () => reject(signal.reason));
    return promise;
  }
  const request = (n: number, kind: 'rows' | 'reports' | 'note'): CitationRequest => ({
    what: 'answer',
    sentence: `S${n}`,
    ds: `ds${n}`,
    at: 'commit:4',
    rows:
      kind === 'rows'
        ? [{ n: 1, cells: [{ name: 's', term: { type: 'uri', value: 'urn:a' } }] }]
        : [],
    points:
      kind === 'reports' ? [{ n: 1, text: 'P', reports: ['urn:r'], findings: ['urn:f'] }] : [],
    reports:
      kind === 'reports'
        ? [
            {
              iri: 'urn:r',
              title: `report ${n}`,
              findings: [
                {
                  iri: 'urn:f',
                  text: 'F',
                  cites: ['<<( <urn:a> <urn:p> <urn:b> )>>'],
                  claims: [],
                  decisions: [],
                },
              ],
            },
          ]
        : [],
    retrieval: [],
    ...(kind === 'note' ? { note: `note ${n}` } : {}),
  });

  function start(honors: boolean) {
    held = [];
    honorsAbort = honors;
    vi.stubGlobal('fetch', (path: string, init: RequestInit = {}) => {
      const url = new URL(path, 'http://localhost');
      const parts = url.pathname.split('/');
      const ds = parts.find((p) => /^ds\d+$/.test(p)) ?? '';
      return hold(ds, init.signal ?? undefined, (of) => {
        if (url.pathname.endsWith('/recall'))
          return reply({
            dataset: ds,
            commit: 4,
            entities: [
              {
                iri: '<urn:a>',
                types: [],
                hop: 0,
                facts: [{ s: '<urn:a>', p: '<urn:p>', o: '<urn:b>', citation: 1 }],
              },
            ],
            citations: [{ id: 1, graph: 'default', quote: `quote ${of}` }],
            conflicts: [],
            truncated: false,
            prefixes: {},
          });
        if (url.pathname.includes('commits'))
          return reply({
            head: 100 + of,
            complete: true,
            commits: [{ seq: 100 + of, kind: 'update' }],
            next: null,
          });
        const report = {
          iri: 'urn:r',
          title: `report ${of}`,
          status: 'reviewed',
          sourceCommit: 3,
          findings: [],
        };
        return parts.length > 5 || url.searchParams.has('iri')
          ? reply({ iri: 'urn:c', report })
          : reply({ available: true, communities: [{ iri: 'urn:c', report }] });
      });
    });
  }
  const state = () =>
    JSON.stringify([
      trace.request,
      trace.claims,
      trace.reports,
      trace.evidence,
      trace.reportRead,
      trace.head,
      trace.headError,
      trace.headLoading,
      trace.readAt,
      trace.phase,
    ]);

  propTest(
    'shows only what was read for the sentence that is open',
    { ...simOptions, maxRuns: 120 },
    property(
      gen.array(
        gen.frequency([
          [
            3,
            gen.record({
              do: gen.constant('open' as const),
              kind: gen.constantFrom('rows', 'reports', 'reports', 'note'),
            }),
          ],
          [1, gen.constant({ do: 'close' as const })],
          [1, gen.constant({ do: 'retry' as const })],
          [
            8,
            gen.record({
              do: gen.constant('answer' as const),
              back: gen.int(0, 5),
              ok: gen.bool(0.8),
            }),
          ],
        ]),
        { minLength: 1, maxLength: 30 },
      ),
      gen.bool(0.5),
      async (sequence, honors, cx) => {
        start(honors);
        let opened = 0;
        const check = () => {
          const current = trace.request ? opened : 0;
          if (current)
            for (const [, of] of state().matchAll(/(?:quote|report|down|note) (\d+)/g))
              expect(Number(of), 'whose answer is shown').toBe(current);
          if (current && trace.head) expect(trace.head.head).toBe(100 + current);
          for (const h of held)
            if (h.of !== current) expect(h.signal?.aborted, 'an old read goes on').toBe(true);
        };
        for (const action of sequence) {
          if (action.do === 'open') trace.open(request(++opened, action.kind));
          else if (action.do === 'close') trace.close();
          else if (action.do === 'retry') trace.retry();
          else if (held.length) {
            const [h] = held.splice(action.back % held.length, 1);
            const before = state();
            const late = h.signal?.aborted;
            h.answer(action.ok);
            await settle();
            if (late) {
              cx.collect('late');
              expect(state(), 'after an answer that was given up').toBe(before);
            }
          }
          await settle();
          check();
        }
        while (held.length) {
          held.splice(0, 1)[0].answer(true);
          await settle();
        }
        check();
        // every read was answered, so nothing still loads
        if (trace.request) expect([trace.phase, trace.headLoading]).not.toContain('loading');
        expect(trace.headLoading && !!trace.request).toBe(false);
        trace.close();
      },
    ).cover('late', 2),
  );
});

// --- a co-editing room ------------------------------------------------------------------------

describe('a co-editing room', () => {
  type Action =
    | { do: 'event'; kind: 'snapshot' | 'update' | 'delta' | 'resync' | 'denied' }
    | { do: 'join'; back: number; status: number | undefined }
    | { do: 'stream'; status: number | undefined }
    | { do: 'edit' | 'draft'; on: boolean }
    | { do: 'tick'; ms: number }
    | { do: 'stop' };
  const actions = gen.array(
    gen.frequency([
      [
        8,
        gen.record({
          do: gen.constant('event'),
          kind: gen.frequency([
            [15, gen.constant('snapshot')],
            [6, gen.constantFrom('update', 'delta', 'resync')],
            [1, gen.constant('denied')],
          ] as [number, ReturnType<typeof gen.constant<string>>][]),
        }),
      ],
      [
        8,
        gen.record({
          do: gen.constant('join'),
          back: gen.int(0, 2),
          status: gen.frequency<number | undefined>([
            [8, gen.constant(undefined)],
            [1, gen.constantFrom(403, 404, 500)],
          ]),
        }),
      ],
      [
        1,
        gen.record({
          do: gen.constant('stream'),
          status: gen.constantFrom(undefined, undefined, 500, 403),
        }),
      ],
      [2, gen.record({ do: gen.constant('edit'), on: gen.bool() })],
      [4, gen.record({ do: gen.constant('draft'), on: gen.bool() })],
      [4, gen.record({ do: gen.constant('tick'), ms: gen.constantFrom(200, 2000, 20_000) })],
      [1, gen.constant({ do: 'stop' })],
    ] as [number, ReturnType<typeof gen.constant<Action>>][]),
    { minLength: 1, maxLength: 40 },
  );

  /** A room whose every request the test answers. Each list of editors names its number. */
  function openRoom() {
    type Join = {
      n: number;
      mode?: string;
      answer: (r: CoeditPresenceResponse) => void;
      refuse: (e: unknown) => void;
    };
    const joins: Join[] = [];
    let stream: {
      on: (e: CoeditEvent) => void;
      end: () => void;
      fail: (e: unknown) => void;
      signal?: AbortSignal;
    } | null = null;
    let serial = 0;
    const room = {
      joins,
      sent: 0,
      left: 0,
      ended: false,
      /** The heartbeats sent, and the newest one whose answer was shown. */
      beats: new Set<number>(),
      shown: 0,
      log: [] as string[],
      faults: [] as string[],
      get stream() {
        return stream;
      },
      editors: (n: number) => [
        { sessionId: `s${n}`, principal: 'x', displayName: `${n}`, mode: 'viewing' as const },
      ],
      reply: (j: Join) => ({ editors: room.editors(j.n) }) as unknown as CoeditPresenceResponse,
      next: () => ++serial,
      handle: null as unknown as ReturnType<typeof startCoeditRoom>,
    };
    const publish = (what: string) => {
      room.log.push(what);
      if (room.ended) room.faults.push(`${what} after the room ended`);
    };
    room.handle = startCoeditRoom(
      {
        target: 'onto',
        entity: 'urn:a',
        graph: null,
        canEdit: true,
        drafting: false,
        getDisplayName: () => undefined,
        getFrameCommit: () => 4,
        ownCommits: new Set(),
        onEditors: (editors) => {
          if (!editors.length) {
            room.shown = 0;
            return;
          }
          const n = Number(editors[0].sessionId.slice(1));
          publish(`editors ${n}`);
          // a list streamed since a heartbeat went out may be older or newer than its answer
          if (room.beats.has(n) && n < room.shown)
            room.faults.push(`the answer ${n} after the answer ${room.shown}`);
          if (room.beats.has(n)) room.shown = n;
        },
        onStatus: (status) => {
          if (status) room.ended = true;
        },
        onReload: () => publish('reload'),
      },
      {
        createSessionId: () => 'self',
        join: (_, req, signal) => {
          if (room.left || signal?.aborted) publish('a join after leaving');
          room.sent++;
          room.beats.add(++serial);
          const n = serial;
          return new Promise((answer, refuse) => joins.push({ n, mode: req.mode, answer, refuse }));
        },
        leave: async () => {
          room.left++;
        },
        stream: (_, __, on, signal) => {
          if (room.ended) publish('a stream');
          return new Promise<void>((end, fail) => (stream = { on, end, fail, signal }));
        },
      } as Parameters<typeof startCoeditRoom>[1],
    );
    return room;
  }

  propTest(
    'shows the newest editors and does nothing after it ended',
    { ...simOptions, maxRuns: 150 },
    property(actions, async (sequence, cx) => {
      const timers = vi.getTimerCount();
      const room = openRoom();
      const act = (action: Action) => {
        switch (action.do) {
          case 'event': {
            const n = room.next();
            const editors = room.editors(n);
            const event = {
              snapshot: { type: 'presence', action: 'snapshot', editors, headCommit: 4 },
              update: { type: 'presence', action: 'update', editors },
              delta: { type: 'delta', commit: 5, added: [], removed: [], truncated: false },
              resync: { type: 'resync', editors },
              denied: { type: 'error', code: 'access-changed', error: 'denied' },
            }[action.kind];
            return room.stream?.on(event as unknown as CoeditEvent);
          }
          case 'join': {
            const { joins } = room;
            if (!joins.length) return;
            const at = joins.length - 1 - (action.back % joins.length);
            const [join] = joins.splice(at, 1);
            if (at < joins.length) cx.collect('overtaken');
            if (action.status) return join.refuse(new api.ApiError(action.status, 'refused'));
            return join.answer(room.reply(join));
          }
          case 'stream':
            if (action.status) return room.stream?.fail(new api.ApiError(action.status, 'down'));
            return room.stream?.end();
          case 'edit':
            return room.handle.setCanEdit(action.on);
          case 'draft':
            return room.handle.setDrafting(action.on);
          case 'tick':
            return void vi.advanceTimersByTime(action.ms);
          case 'stop':
            void room.handle.stop();
            room.ended = true;
        }
      };
      for (const action of sequence) {
        act(action);
        await settle();
        expect(room.faults).toEqual([]);
      }
      void room.handle.stop();
      room.ended = true;
      for (const j of room.joins) j.answer(room.reply(j));
      room.stream?.on({
        type: 'resync',
        editors: room.editors(room.next()),
      } as unknown as CoeditEvent);
      room.stream?.end();
      await settle();
      vi.advanceTimersByTime(60_000);
      await settle();
      expect(room.faults).toEqual([]);
      expect(room.left, 'leaves sent').toBe(room.sent ? 1 : 0);
      expect(vi.getTimerCount(), 'timers left').toBe(timers);
    }).cover('overtaken', 1),
  );

  test('the answer to an earlier heartbeat does not replace a newer list', async () => {
    const room = openRoom();
    room.stream?.on({
      type: 'presence',
      action: 'snapshot',
      editors: room.editors(room.next()),
    } as unknown as CoeditEvent);
    room.handle.setDrafting(true);
    const [first, second] = room.joins;
    first.answer(room.reply(first));
    await settle();
    expect(room.log.at(-1), 'the answer to the opening heartbeat').toBe(`editors ${first.n}`);
    room.handle.setDrafting(false);
    const third = room.joins[2];
    third.answer(room.reply(third));
    await settle();
    second.answer(room.reply(second));
    await settle();
    expect(room.log.at(-1)).toBe(`editors ${third.n}`);
    await room.handle.stop();
  });
});
