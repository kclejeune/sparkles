// Randomized action sequences over the client's requests. `tear` draws a sequence, shrinks a
// failing one and prints a `tpbt2_` token that replays it (`PBT_REPLAY=…`). `PBT_SEED` and
// `PBT_MAX_RUNS` change the default draw.
//
// The real client runs against a server at the `fetch` boundary, which holds every request
// until the sequence answers it, in any order. Its clock is virtual, so that delays, deadlines
// and timers that outlive a request are exact.

import assert from 'node:assert/strict';
import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import {
  BudgetExceededError,
  CancelledError,
  InvalidInputError,
  QueryTimeoutError,
  RdfSyntaxError,
  SparklesClient,
  SparklesError,
  UnsupportedError,
} from '../dist/index.js';
import { previewMediaType, readUpdatePreview } from '../dist/preview.js';

// The seed is fixed, so that a run of the suite always draws the same sequences.
// Slower CI runners (such as Intel macOS) can exceed tear's default 30s health-check
// budget during full GC trials; the node:test timeout still bounds total runtime.
registerProfile('transport', { slowCaseMs: null, totalGenerationTimeoutMs: null });
const options = {
  seed: 20261227,
  failureDir: 'none',
  maxRuns: 400,
  profile: 'transport',
  timeout: 120_000,
};
const BASE = 'http://example.test';

// A deadline must hold when the objects that only a pending request keeps are collected.
setFlagsFromString('--expose-gc');
const collectGarbage = runInNewContext('gc');

/** Let the promises and stream callbacks that are ready run. */
const settle = async () => {
  for (let i = 0; i < 4; i++) await new Promise((resolve) => setImmediate(resolve));
};

/** The timers and the date of the client, which only `tick` moves. */
class Clock {
  now = 0;
  timers = new Map();
  #id = 0;
  add(run, ms, deadline = false) {
    this.timers.set(++this.#id, { at: this.now + ms, run, deadline });
    return this.#id;
  }
  /** Timers that hold the process open. A platform deadline does not. */
  get held() {
    return [...this.timers.values()].filter((timer) => !timer.deadline).length;
  }
  async tick(ms) {
    const end = this.now + ms;
    for (;;) {
      const [id, next] =
        [...this.timers].filter(([, t]) => t.at <= end).sort((a, b) => a[1].at - b[1].at)[0] ?? [];
      if (!next) break;
      this.timers.delete(id);
      this.now = Math.max(this.now, next.at);
      next.run();
      await settle();
    }
    this.now = end;
  }
  async use(run) {
    const saved = [globalThis.setTimeout, globalThis.clearTimeout, AbortSignal.timeout, Date.now];
    const unhandled = [];
    const listener = (reason) => unhandled.push(reason);
    process.on('unhandledRejection', listener);
    globalThis.setTimeout = (callback, ms = 0) => this.add(callback, ms);
    globalThis.clearTimeout = (id) => this.timers.delete(id);
    Date.now = () => this.now;
    AbortSignal.timeout = (ms) => {
      const controller = new AbortController();
      const expire = () => controller.abort(new DOMException('expired', 'TimeoutError'));
      this.add(expire, ms, true);
      return controller.signal;
    };
    try {
      await run();
      await settle();
      assert.deepEqual(unhandled, [], 'unhandled rejections');
    } finally {
      [globalThis.setTimeout, globalThis.clearTimeout, AbortSignal.timeout, Date.now] = saved;
      process.off('unhandledRejection', listener);
    }
  }
}

const REPORT = {
  dataset: 'wiki',
  datasetId: 'id',
  dryRun: true,
  committed: false,
  wouldCommit: true,
  outcome: 'commit',
  head: 7,
  commit: {
    seq: 8,
    parent: 7,
    kind: 'update',
    ref: 'commit:8',
    generation: 'gen-0000',
    bulk: false,
  },
  graphs: [{ graph: null, inserted: 1, deleted: 0 }],
  storage: { status: 'fits' },
};
const DISCOVERY = {
  paths: {
    '/{ds}/update': { post: { requestBody: { content: { [previewMediaType]: {} } } } },
  },
};
const RETRYABLE = [429, 502, 503, 504];

class Server {
  session = 1;
  requests = [];
  held = [];
  bodies = [];
  sentAborted = 0;
  /** The writes that took effect, by operation. */
  applied = [];
  /** The tokens that a read of the caller gave out, and those that a write used. */
  tokens = new Map();
  used = new Set();
  constructor(clock, honorsSignal) {
    this.clock = clock;
    this.honorsSignal = honorsSignal;
  }

  fetch = async (request) => {
    // like `fetch`, which sends nothing for an aborted signal
    if (this.honorsSignal) request.signal.throwIfAborted();
    if (request.signal.aborted) this.sentAborted++;
    const url = new URL(request.url);
    const text = await request.clone().text();
    const kind =
      url.pathname === '/api/v1/auth/me'
        ? 'whoami'
        : url.pathname === '/api/v1/openapi.json'
          ? 'discovery'
          : request.headers.get('content-type') === previewMediaType
            ? 'preview'
            : url.pathname.endsWith('/update')
              ? 'write'
              : 'read';
    const op = /urn:op:(\d+)/.exec(text)?.[1];
    const csrf = request.headers.get('x-sparkles-csrf');
    const received = { kind, op: op && Number(op), csrf, session: this.session, answered: null };
    received.at = this.clock.now;
    received.seq = this.requests.push(received);
    return new Promise((resolve, reject) => {
      const drop = () => {
        this.held = this.held.filter((other) => other !== received);
        reject(request.signal.reason);
      };
      if (this.honorsSignal) request.signal.addEventListener('abort', drop, { once: true });
      received.reply = resolve;
      received.fail = () => reject(new TypeError('fetch failed'));
      this.held.push(received);
    });
  };

  /** A response body that records whether the client let go of it. */
  #body(text, stalls) {
    const body = { open: true, stalls, at: this.clock.now };
    this.bodies.push(body);
    const bytes = new TextEncoder().encode(text);
    let at = 0;
    return new ReadableStream(
      {
        pull(controller) {
          if (at < bytes.length) controller.enqueue(bytes.slice(at, (at += 40)));
          else if (stalls) return new Promise(() => {});
          else {
            body.open = false;
            controller.close();
          }
        },
        cancel() {
          body.open = false;
        },
      },
      { highWaterMark: 0 },
    );
  }

  answer(index, how) {
    if (!this.held.length) return;
    const [request] = this.held.splice(index % this.held.length, 1);
    const { kind, op } = request;
    // only the receipt of a write is torn
    if (how.how === 'torn' && kind !== 'write') how = { how: 'ok' };
    request.answered = { at: this.clock.now, how: how.how, wait: 0 };
    const json = (value, status = 200, headers = {}, stalls = false) => {
      request.answered.status = status;
      request.reply(
        new Response(
          this.#body(typeof value === 'string' ? value : JSON.stringify(value), stalls),
          {
            status,
            headers: { 'content-type': 'application/json', ...headers },
          },
        ),
      );
    };
    // the server compares the token with the session that is current when it acts
    if (
      (kind === 'write' || kind === 'preview') &&
      request.csrf !== null &&
      !request.csrf.startsWith(`${this.session}.`)
    )
      return json({ error: 'csrf' }, 403);
    switch (how.how) {
      case 'drop':
        if (kind === 'write' && how.late) this.applied.push(op);
        return request.fail();
      case 'busy': {
        request.answered.wait = how.after === null ? 0 : how.after * 1000;
        const headers = how.after === null ? {} : { 'retry-after': String(how.after) };
        if (how.date && how.after !== null) {
          // an HTTP date has whole seconds
          const until = Math.ceil(this.clock.now / 1000 + how.after) * 1000;
          headers['retry-after'] = new Date(until).toUTCString();
          request.answered.wait = until - this.clock.now;
        }
        if (how.plain) headers['content-type'] = 'text/plain';
        const body = { error: 'busy', ...(how.final && { retryable: false }) };
        request.answered.final = (how.final && !how.plain) || request.answered.wait > 60_000;
        return json(body, how.status, headers, how.stalls);
      }
      case 'refuse':
        return json({ error: 'refused' }, how.status);
      case 'redirect':
        return json('', 307, { location: '/elsewhere' });
      default: {
        const stalls = how.how === 'stall';
        if (kind === 'whoami') {
          const token = `${request.session}.${request.seq}`;
          this.tokens.set(token, request);
          return json({ csrfToken: token }, 200, {}, stalls);
        }
        if (kind === 'discovery') return json(DISCOVERY, 200, {}, stalls);
        if (kind === 'read')
          return json(
            { head: {}, boolean: op % 2 === 0 },
            200,
            { 'content-type': 'application/sparql-results+json' },
            stalls,
          );
        if (kind === 'preview')
          return json(
            { ...REPORT, head: op },
            200,
            { 'Sparkles-Dry-Run': 'true', 'Sparkles-Dry-Run-Outcome': 'commit' },
            stalls,
          );
        this.applied.push(op);
        const commit = { seq: op, kind: 'update', inserted: 1, deleted: 0 };
        const receipt = { datasetId: 'id', committed: true, commit };
        return json(how.how === 'torn' ? '{"commit":' : receipt, 200, {}, stalls);
      }
    }
  }
}

const index = gen.int({ min: 0, max: 7 });
const deadline = gen.frequency([
  [3, gen.constant(undefined)],
  [1, gen.constantFrom(1, 700, 2500)],
]);
const answer = gen.record({
  do: gen.constant('answer'),
  at: gen.int({ min: 0, max: 2 }),
  how: gen.frequency([
    [14, gen.constant({ how: 'ok' })],
    [
      6,
      gen.record({
        how: gen.constant('busy'),
        status: gen.constantFrom(...RETRYABLE),
        after: gen.constantFrom(0, null, 1, 2, 61),
        date: gen.bool(),
        plain: gen.bool(),
        final: gen.frequency([
          [4, gen.constant(false)],
          [1, gen.constant(true)],
        ]),
        stalls: gen.frequency([
          [4, gen.constant(false)],
          [1, gen.constant(true)],
        ]),
      }),
    ],
    [2, gen.record({ how: gen.constant('refuse'), status: gen.constantFrom(401, 403, 413, 422) })],
    [2, gen.record({ how: gen.constant('drop'), late: gen.bool() })],
    [2, gen.constant({ how: 'stall' })],
    [1, gen.constant({ how: 'torn' })],
    [1, gen.constant({ how: 'redirect' })],
  ]),
});
const start = gen.record({
  do: gen.constant('start'),
  kind: gen.constantFrom('read', 'write', 'batch', 'preview', 'read'),
  timeout: deadline,
});
/** How far the client gets before the next action: a few promise steps, or until it waits. */
const steps = gen.frequency([
  [3, gen.constant(null)],
  [1, gen.int({ min: 0, max: 12 })],
]);
const sequence = gen.array(
  gen.tuple(
    gen.frequency([
      [5, start],
      [14, answer],
      [1, gen.record({ do: gen.constant('abort'), at: index })],
      [3, gen.record({ do: gen.constant('tick'), ms: gen.constantFrom(1, 250, 1000, 2000) })],
      [1, gen.constant({ do: 'rotate' })],
    ]),
    steps,
  ),
  { minLength: 6, maxLength: 40 },
);
const setup = gen.record({
  csrf: gen.constantFrom('none', 'provider', 'whoami'),
  maxRetries: gen.constantFrom(2, 0, 1, 3),
  idle: gen.option(gen.constant(500), { nil: undefined }),
  honorsSignal: gen.bool(),
  // rare, since a full collection takes longer than a sequence
  collects: gen.frequency([
    [7, gen.constant(false)],
    [1, gen.constant(true)],
  ]),
});

const STATEMENTS = 3;
async function run({ csrf, maxRetries, idle, honorsSignal, collects }, actions, cx) {
  const clock = new Clock();
  await clock.use(async () => {
    const server = new Server(clock, honorsSignal);
    let provided = 0;
    const client = new SparklesClient(BASE, {
      fetch: server.fetch,
      maxRetries,
      transferIdleTimeout: idle,
      ...(csrf !== 'none' && { credentials: 'include' }),
      ...(csrf === 'provider' && {
        csrfToken: async () => {
          const token = `${server.session}.p${++provided}`;
          server.tokens.set(token, null);
          return token;
        },
      }),
    });
    const ds = client.dataset('wiki');
    const ops = [];
    /** An answer is on its way to the caller, and can still come before an abort. */
    let racing = false;

    const begin = (kind, timeout) => {
      const id = ops.length;
      const controller = new AbortController();
      const op = { id, kind, timeout, controller, started: clock.now, ended: null };
      ops.push(op);
      const call = { signal: controller.signal, timeout };
      const update = `INSERT DATA { <urn:op:${id}> <urn:p> 1 }`;
      const promise = {
        read: () => ds.ask(`ASK { <urn:op:${id}> ?p ?o }`, call),
        write: () => ds.update(update, call),
        batch: () => ds.batch(Array(STATEMENTS).fill(update), call),
        preview: () => ds.previewUpdate(update, call),
      }[kind]();
      promise.then(
        (value) => (op.ended = { value, at: clock.now }),
        (error) => (op.ended = { error, at: clock.now }),
      );
    };

    const check = () => {
      assert.equal(server.sentAborted, 0, 'an aborted request was sent');
      for (const op of ops) {
        const sent = server.requests.filter((request) => request.op === op.id);
        const write = op.kind === 'write' || op.kind === 'batch';
        const last = sent.at(-1);
        assert(sent.length <= (op.kind === 'read' ? maxRetries + 1 : 1), 'too many attempts');
        for (const [i, request] of sent.entries()) {
          const before = sent[i - 1]?.answered;
          if (i === 0) continue;
          assert(RETRYABLE.includes(before?.status) && !before.final, 'retried a final answer');
          assert(request.at >= before.at + before.wait, 'retried before Retry-After');
        }
        if (write && sent.length && csrf !== 'none') {
          const [{ csrf: token }] = sent;
          // a refused read of the caller leaves the write without a token
          if (token !== null) {
            assert(server.tokens.has(token), 'an unknown token');
            assert(op.token === token || !server.used.has(token), 'a token was used twice');
            server.used.add((op.token = token));
          } else assert.equal(csrf, 'whoami');
        }
        const effects = server.applied.filter((id) => id === op.id).length;
        assert(effects <= 1 && (effects === 0 || write), 'an effect without a write');

        const expired = op.timeout !== undefined && clock.now >= op.started + op.timeout;
        if (op.controller.signal.aborted || expired) assert(op.ended, 'an ended request waits');
        if (!op.ended || op.checked) continue;
        op.checked = true;
        op.attempts = sent.length;
        const { error, value } = op.ended;
        if (!error) {
          assert.equal(last.answered.how, 'ok', 'a success that the server did not give');
          if (op.kind === 'read') assert.equal(value, op.id % 2 === 0);
          else if (op.kind === 'preview') assert.equal(value.head, BigInt(op.id));
          else {
            assert.equal(value.receipt.commit.seq, BigInt(op.id));
            assert.equal(effects, 1);
          }
          cx.collect(`${op.kind} succeeded`);
          continue;
        }
        assert(
          last?.answered?.how !== 'ok' || last.answered.status !== 200 || op.stopped,
          `${error}`,
        );
        if (op.stopped?.alone && !(op.ended.at < op.stopped.at))
          assert(error instanceof op.stopped.as, `${op.stopped.as.name}, not ${error}`);
        if (!write) continue;
        // a failed read of the caller rejects as `fetch` does, before the write is sent
        assert(!last || error instanceof SparklesError, `an unclassified ${error}`);
        assert(!error.details?.retryable, 'a retryable write');
        const outcome = error.details?.writeOutcome;
        if (!last) assert.equal(outcome, undefined, 'the outcome of a write never sent');
        else if (effects || !last.answered)
          assert.equal(outcome, 'unknown', 'a write that may have taken effect');
        else if (!op.stopped && last.answered.status >= 400) assert.equal(outcome, undefined);
        if (effects) cx.collect('an unknown outcome');
        if (op.kind === 'batch' && error.details?.status === 413) {
          assert(error instanceof BudgetExceededError);
          assert.equal(error.details.statements, STATEMENTS);
        }
      }
      for (const op of ops)
        if (op.checked)
          assert.equal(
            server.requests.filter((request) => request.op === op.id).length,
            op.attempts,
            'a request after its operation ended',
          );
    };
    const abort = (op) => {
      if (op.ended || op.controller.signal.aborted) return;
      op.stopped ??= { as: CancelledError, at: clock.now, alone: !racing };
      op.controller.abort();
    };

    const advance = async (ms) => {
      // time passes only once the work that is ready has run
      await settle();
      racing = false;
      for (const op of ops) {
        const at = op.started + op.timeout;
        if (!op.ended && !op.stopped && at <= clock.now + ms)
          op.stopped = { as: QueryTimeoutError, at, alone: idle === undefined };
      }
      await clock.tick(ms);
    };

    let collected = !collects;
    for (const [action, steps] of actions) {
      if (!collected && ['tick', 'abort'].includes(action.do) && ops.some((op) => !op.ended)) {
        await settle();
        collectGarbage();
        collected = true;
      }
      switch (action.do) {
        case 'start':
          begin(action.kind, action.timeout);
          break;
        case 'answer':
          server.answer(action.at, action.how);
          break;
        case 'abort':
          if (ops.length) abort(ops[action.at % ops.length]);
          break;
        case 'rotate':
          server.session++;
          break;
        case 'tick':
          await advance(action.ms);
          break;
      }
      if (steps !== null) {
        racing ||= action.do === 'answer';
        for (let i = 0; i < steps; i++) await null;
        continue;
      }
      await settle();
      await advance(0);
      racing = false;
      check();
    }
    await settle();
    racing = false;
    check();

    if (idle !== undefined) {
      await advance(idle);
      await settle();
      const stuck = server.bodies.filter((body) => body.open && body.at + idle <= clock.now);
      assert.deepEqual(stuck, [], 'a stalled transfer outlived the idle timeout');
    }
    if (collects) collectGarbage();
    for (const op of ops) abort(op);
    await settle();
    check();
    // an answer that arrives after its request ended must change nothing
    while (server.held.length) server.answer(0, { how: 'ok' });
    await settle();
    check();
    assert.equal(clock.held, 0, 'a timer outlived its request');
    assert(!server.bodies.some((body) => body.open), 'a response body was not released');
    if (ops.some((op) => op.attempts > 1)) cx.collect('retried');
    if (server.requests.some((request) => request.answered?.status === 403)) cx.collect('refused');
  });
}

propTest(
  'requests end once, retry only safe reads and never act after they end',
  options,
  property(setup, sequence, run)
    .cover('read succeeded', 10)
    .cover('write succeeded', 3)
    .cover('batch succeeded', 3)
    .cover('preview succeeded', 1)
    .cover('retried', 1)
    .cover('refused', 3)
    .cover('an unknown outcome', 5),
);
