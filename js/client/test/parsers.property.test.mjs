// Property tests for streaming SPARQL JSON and N-Quads parsers and `RemoteResult` cursors
// in `@sparkles-db/client` (`parsers.ts`, `index.ts`, `transport.ts`).
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import { Parser as N3Parser, Writer as N3Writer } from 'n3';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import {
  CancelledError,
  RdfSyntaxError,
  SparklesClient,
  SparklesError,
  factory,
} from '../dist/index.js';
import { parseNQuad } from '../dist/parsers.js';
import {
  areDatasetsIsomorphic,
  chunkPlanGen,
  chunkedStream,
  formatNQuadsDoc,
  partitionBytes,
  quadGen,
  selectResultGen,
  toBindingsRows,
  toSparqlJsonDoc,
} from '../../common/test/fixtures/rdf-generators.mjs';

registerProfile('parsers', { slowCaseMs: null, totalGenerationTimeoutMs: null });
const options = {
  seed: 20261230,
  failureDir: 'none',
  maxRuns: 400,
  profile: 'parsers',
  timeout: 60_000,
};

const JSON_HEADERS = { 'content-type': 'application/sparql-results+json' };
const NQ_HEADERS = { 'content-type': 'application/n-quads' };
const encoder = new TextEncoder();

const turn = () => new Promise((resolve) => setImmediate(resolve));
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;

async function settled(promise, what, ms = 5000) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new assert.AssertionError({ message: `${what} hung` })), ms);
  });
  try {
    return await Promise.race([promise, late]);
  } finally {
    clearTimeout(timer);
  }
}

function makeDataset(fetch) {
  return new SparklesClient('http://example.test', { fetch, maxRetries: 0 }).dataset('wiki');
}

function trackingFactory() {
  const created = new WeakSet();
  return {
    created,
    factory: {
      namedNode(v) {
        const t = factory.namedNode(v);
        created.add(t);
        return t;
      },
      blankNode(v) {
        const t = factory.blankNode(v);
        created.add(t);
        return t;
      },
      literal(v, langOrDt) {
        const t = factory.literal(v, langOrDt);
        created.add(t);
        return t;
      },
      variable(v) {
        const t = factory.variable(v);
        created.add(t);
        return t;
      },
      defaultGraph() {
        return factory.defaultGraph();
      },
      quad(s, p, o, g) {
        const q = factory.quad(s, p, o, g);
        created.add(q);
        return q;
      },
    },
  };
}

// ------------------------------------------------ SPARQL JSON chunk-partition invariance ----

propTest(
  'SPARQL JSON SELECT and ASK produce identical rows and metadata under arbitrary byte chunks',
  options,
  property(
    selectResultGen({ maxVars: 5, maxRows: 8, allowTripleTerms: true, allowDirection: true }),
    gen.record({
      resultsFirst: gen.bool(),
      pretty: gen.bool(),
      extraFields: gen.bool(),
      legacyTyped: gen.bool(),
      preserveLangCase: gen.bool(),
      asyncYield: gen.bool(),
      customFactory: gen.bool(),
    }),
    chunkPlanGen,
    async (data, fmt, plan, cx) => {
      cx.collect(plan.strategy);
      if (fmt.resultsFirst) cx.collect('late head');
      const doc = toSparqlJsonDoc(data, fmt);
      const bytes = encoder.encode(doc);
      const chunks = partitionBytes(bytes, plan);
      const expected = toBindingsRows(data.rows);
      const custom = fmt.customFactory ? trackingFactory() : null;
      const callOpts = custom ? { factory: custom.factory } : {};

      const single = await makeDataset(
        async () => new Response(bytes, { headers: JSON_HEADERS }),
      ).select('SELECT * WHERE {}', callOpts);
      const singleRows = await single.toArray();

      const input = chunkedStream(chunks, { asyncYield: fmt.asyncYield });
      const chunked = await makeDataset(
        async () => new Response(input.body, { headers: JSON_HEADERS }),
      ).select('SELECT * WHERE {}', callOpts);
      assert.ok(Object.isFrozen(chunked.variables));
      const chunkedRows = await chunked.toArray();

      assert.deepEqual(
        chunked.variables.map((v) => v.value),
        data.variables,
      );
      assert.deepEqual(
        single.variables.map((v) => v.value),
        data.variables,
      );
      if (custom) {
        for (const v of chunked.variables) assert.ok(custom.created.has(v));
      }
      assert.equal(chunkedRows.length, expected.length);
      assert.equal(singleRows.length, expected.length);
      for (let i = 0; i < expected.length; i++) {
        assert.ok(chunkedRows[i].equals(singleRows[i]), `row ${i} chunked vs single`);
        assert.ok(chunkedRows[i].equals(expected[i]), `row ${i} chunked vs expected`);
      }
      assert.equal(input.body.locked, false);

      // Also verify ASK booleans under the same byte-chunk partition.
      const askBool = (data.rows.length + data.variables.length) % 2 === 0;
      const askDoc = JSON.stringify(
        fmt.resultsFirst
          ? { boolean: askBool, head: {}, ...(fmt.extraFields ? { note: '☃' } : {}) }
          : { head: {}, boolean: askBool },
      );
      const askChunks = partitionBytes(encoder.encode(askDoc), plan);
      const askInput = chunkedStream(askChunks, { asyncYield: fmt.asyncYield });
      const gotAsk = await makeDataset(
        async () => new Response(askInput.body, { headers: JSON_HEADERS }),
      ).ask('ASK {}');
      assert.equal(gotAsk, askBool);
      assert.equal(askInput.body.locked, false);
    },
  )
    .cover('oneByte', 10)
    .cover('midUtf8', 15)
    .cover('random', 15)
    .cover('late head', 25),
);

// -------------------------------------------------- N-Quads chunk-partition & N3 oracle ----

propTest(
  'N-Quads streaming produces identical quads under arbitrary byte chunks and escapes',
  options,
  property(
    gen.array(
      quadGen({
        allowNamedGraph: true,
        allowBlankGraph: true,
        allowTripleTerms: true,
        allowDirection: true,
        maxDepth: 2,
      }),
      { minLength: 0, maxLength: 10 },
    ),
    gen.record({
      mode: gen.constantFrom('standard', 'unicode'),
      crlf: gen.bool(),
      trailingNewline: gen.bool(),
      comments: gen.bool(),
      asyncYield: gen.bool(),
    }),
    chunkPlanGen,
    async (quads, fmt, plan, cx) => {
      cx.collect(fmt.mode);
      cx.collect(plan.strategy);
      const doc = formatNQuadsDoc(quads, fmt);
      const bytes = encoder.encode(doc);
      const chunks = partitionBytes(bytes, plan);

      const single = await makeDataset(
        async () => new Response(bytes, { headers: NQ_HEADERS }),
      ).construct('CONSTRUCT {} WHERE {}');
      const singleRows = await single.toArray();

      const input = chunkedStream(chunks, { asyncYield: fmt.asyncYield });
      const chunked = await makeDataset(
        async () => new Response(input.body, { headers: NQ_HEADERS }),
      ).construct('CONSTRUCT {} WHERE {}');
      const chunkedRows = await chunked.toArray();

      assert.equal(singleRows.length, quads.length);
      assert.equal(chunkedRows.length, quads.length);
      for (let i = 0; i < quads.length; i++) {
        assert.ok(chunkedRows[i].equals(singleRows[i]), `quad ${i} chunked vs single`);
        assert.ok(chunkedRows[i].equals(quads[i]), `quad ${i} chunked vs expected`);
      }
      assert.equal(input.body.locked, false);

      // Direct line-by-line `parseNQuad` agreement.
      const lines = doc.split('\n');
      const direct = [];
      for (const line of lines) {
        const parsed = parseNQuad(line, factory);
        if (parsed) direct.push(parsed);
      }
      assert.equal(direct.length, quads.length);
      for (let i = 0; i < quads.length; i++) assert.ok(direct[i].equals(quads[i]));
    },
  )
    .cover('unicode', 25)
    .cover('oneByte', 10)
    .cover('midUtf8', 15),
);

propTest(
  'N-Quads parser agrees with N3.js Writer and Parser up to blank-node isomorphism',
  { ...options, maxRuns: 350 },
  property(
    gen.array(
      quadGen({
        allowNamedGraph: true,
        allowBlankGraph: true,
        allowTripleTerms: false,
        allowDirection: false,
        asciiBlanks: true,
      }),
      { minLength: 0, maxLength: 10 },
    ),
    chunkPlanGen,
    async (quads, plan) => {
      // 1) N3 Writer -> Sparkles streaming client N-Quads parser
      const writer = new N3Writer({ format: 'N-Quads' });
      for (const q of quads) writer.addQuad(q);
      const n3Text = await new Promise((resolve, reject) =>
        writer.end((err, res) => (err ? reject(err) : resolve(res))),
      );
      const chunks = partitionBytes(encoder.encode(n3Text), plan);
      const input = chunkedStream(chunks);
      const fromN3 = await (
        await makeDataset(async () => new Response(input.body, { headers: NQ_HEADERS })).construct(
          'CONSTRUCT {} WHERE {}',
        )
      ).toArray();
      assert.equal(input.body.locked, false);
      assert.ok(
        areDatasetsIsomorphic(quads, fromN3),
        'Sparkles client N-Quads output should be isomorphic to N3 Writer input',
      );

      // 2) Our N-Quads formatter -> both N3 Parser and Sparkles client parser
      const ourText = formatNQuadsDoc(quads, { mode: 'standard', trailingNewline: true });
      const n3Parsed = new N3Parser({ format: 'N-Quads' })
        .parse(ourText)
        .map((q) => factory.fromQuad(q));
      const clientParsed = await (
        await makeDataset(async () => new Response(ourText, { headers: NQ_HEADERS })).construct(
          'CONSTRUCT {} WHERE {}',
        )
      ).toArray();
      assert.ok(
        areDatasetsIsomorphic(n3Parsed, clientParsed),
        'Sparkles client N-Quads parser should agree with N3 Parser',
      );
    },
  ),
);

// -------------------------------------------- Fault injection: truncation & invalid UTF-8 ----

propTest(
  'truncated SPARQL JSON, truncated N-Quads and invalid UTF-8 reject cleanly without leaks',
  options,
  property(
    selectResultGen({ maxVars: 3, maxRows: 4, allowTripleTerms: true, allowDirection: true }),
    gen.array(
      quadGen({ allowNamedGraph: true, allowTripleTerms: true, allowDirection: true, maxDepth: 1 }),
      { minLength: 1, maxLength: 5 },
    ),
    gen.record({
      kind: gen.constantFrom('truncJson', 'truncNq', 'badUtf8Json', 'badUtf8Nq'),
      cutRatio: gen.int({ min: 0, max: 999 }),
      resultsFirst: gen.bool(),
    }),
    chunkPlanGen,
    async (selectData, quads, fault, plan, cx) => {
      const unhandled = [];
      const onUnhandled = (e) => unhandled.push(e);
      process.on('unhandledRejection', onUnhandled);
      const beforeTimers = timers();
      let input;
      try {
        cx.collect(fault.kind);
        if (fault.kind === 'truncJson' || fault.kind === 'badUtf8Json') {
          const doc = toSparqlJsonDoc(selectData, { resultsFirst: fault.resultsFirst });
          const raw = encoder.encode(doc);
          let corrupted;
          if (fault.kind === 'truncJson') {
            const cut = fault.cutRatio % raw.length; // strictly < raw.length
            corrupted = raw.subarray(0, cut);
          } else {
            const at = fault.cutRatio % (raw.length + 1);
            corrupted = new Uint8Array(raw.length + 2);
            corrupted.set(raw.subarray(0, at), 0);
            corrupted.set([0xc3, 0x28], at); // invalid UTF-8 continuation
            corrupted.set(raw.subarray(at), at + 2);
          }
          input = chunkedStream(partitionBytes(corrupted, plan), { asyncYield: true });
          const ds = makeDataset(async () => new Response(input.body, { headers: JSON_HEADERS }));
          await settled(
            assert.rejects(async () => {
              const res = await ds.select('SELECT * WHERE {}');
              await res.toArray();
            }, RdfSyntaxError),
            fault.kind,
          );
        } else {
          const doc = formatNQuadsDoc(quads, { mode: 'standard', trailingNewline: false });
          const raw = encoder.encode(doc);
          let corrupted;
          if (fault.kind === 'truncNq') {
            // Pick a cut strictly inside the last quad line and never right after a '.'
            // inside a blank-node label like `_:a.b` (which would leave a valid `_:a.` line).
            const lastNl = raw.lastIndexOf(0x0a);
            const lineStart = lastNl + 1;
            const lineLen = raw.length - lineStart;
            let innerCut = Math.min(
              lineStart + 1 + (fault.cutRatio % Math.max(1, lineLen - 1)),
              raw.length - 1,
            );
            while (
              innerCut > lineStart + 1 &&
              (raw[innerCut - 1] === 0x2e || raw[innerCut - 1] === 0x20)
            )
              innerCut--;
            corrupted = raw.subarray(0, innerCut);
          } else {
            const at = fault.cutRatio % (raw.length + 1);
            corrupted = new Uint8Array(raw.length + 2);
            corrupted.set(raw.subarray(0, at), 0);
            corrupted.set([0xff, 0xfe], at);
            corrupted.set(raw.subarray(at), at + 2);
          }
          input = chunkedStream(partitionBytes(corrupted, plan), { asyncYield: true });
          const ds = makeDataset(async () => new Response(input.body, { headers: NQ_HEADERS }));
          await settled(
            assert.rejects(async () => {
              const res = await ds.construct('CONSTRUCT {} WHERE {}');
              await res.toArray();
            }, RdfSyntaxError),
            fault.kind,
          );
        }
        assert.equal(input.body.locked, false, 'reader lock leaked');
      } finally {
        await turn();
        await turn();
        process.off('unhandledRejection', onUnhandled);
      }
      assert.deepEqual(unhandled, [], 'unhandled rejections');
      assert.equal(timers(), beforeTimers, 'leaked timer');
    },
  )
    .cover('truncJson', 15)
    .cover('truncNq', 15)
    .cover('badUtf8Json', 15)
    .cover('badUtf8Nq', 15),
);

// ------------------- Fault injection: delayed producers, pending next(), overlapping return()

propTest(
  'streaming cursors handle delayed producers, cancelled next(), overlapping return() and producer errors',
  options,
  property(
    gen.record({
      format: gen.constantFrom('json', 'nquads'),
      fault: gen.constantFrom(
        'cancelPendingNext',
        'abortPendingNext',
        'overlappingReturn',
        'producerError',
      ),
      readBefore: gen.int({ min: 0, max: 3 }),
      pendingCount: gen.int({ min: 1, max: 3 }),
      returnCount: gen.int({ min: 2, max: 4 }),
      failChunk: gen.int({ min: 0, max: 4 }),
    }),
    async (cfg, cx) => {
      const unhandled = [];
      const onUnhandled = (e) => unhandled.push(e);
      process.on('unhandledRejection', onUnhandled);
      const beforeTimers = timers();
      const rowsCount = 5;

      // Build chunked payloads where each row is its own chunk so we can hang or fail cleanly mid-stream.
      let chunks;
      let headers;
      if (cfg.format === 'json') {
        headers = JSON_HEADERS;
        const head = '{"head":{"vars":["s"]},"results":{"bindings":[';
        const items = Array.from(
          { length: rowsCount },
          (_, i) => `${i ? ',' : ''}{"s":{"type":"uri","value":"urn:s:${i}"}}`,
        );
        chunks = [encoder.encode(head + items[0]), ...items.slice(1).map((s) => encoder.encode(s))];
        if (cfg.fault !== 'cancelPendingNext' && cfg.fault !== 'abortPendingNext') {
          chunks.push(encoder.encode(']}}'));
        }
      } else {
        headers = NQ_HEADERS;
        chunks = Array.from({ length: rowsCount }, (_, i) =>
          encoder.encode(`<urn:s:${i}> <urn:p> "val-${i}-☃" .\n`),
        );
      }

      const hangAfter = cfg.fault === 'cancelPendingNext' || cfg.fault === 'abortPendingNext';
      const failAt =
        cfg.fault === 'producerError' ? Math.min(cfg.failChunk, chunks.length - 1) : -1;
      const injected = new Error('injected producer error');
      const input = chunkedStream(chunks, {
        asyncYield: true,
        hangAfter,
        failAt,
        error: injected,
      });

      const controller = new AbortController();
      const ds = makeDataset(async () => new Response(input.body, { headers }));
      const open = () =>
        cfg.format === 'json'
          ? ds.select('SELECT ?s WHERE {}', { signal: controller.signal })
          : ds.construct('CONSTRUCT {} WHERE {}', { signal: controller.signal });

      async function waitForBlockedRead(result) {
        for (;;) {
          const p = result.next();
          const outcome = await settled(
            Promise.race([
              p.then((step) => ({ kind: 'step', step })),
              input.stalled.then(() => ({ kind: 'stalled' })),
            ]),
            'wait for stall barrier',
          );
          if (outcome.kind === 'stalled') return { blocked: p };
          assert.equal(outcome.step.done, false, 'stream ended before reaching stall barrier');
        }
      }

      async function runFault() {
        cx.collect(`${cfg.format}:${cfg.fault}`);
        if (cfg.fault === 'producerError') {
          // Error may hit during priming (for JSON when failAt === 0) or during iteration.
          let result;
          try {
            result = await settled(open(), 'open for producerError');
          } catch (err) {
            assert.ok(err instanceof SparklesError || err === injected, `unexpected ${err}`);
            assert.equal(input.body.locked, false);
            return;
          }
          await settled(
            assert.rejects(
              async () => {
                while (true) {
                  const step = await result.next();
                  if (step.done) break;
                }
              },
              (err) => err instanceof SparklesError || err === injected,
            ),
            'drain failing stream',
          );
          // Overlapping close/return after error must still resolve cleanly.
          const after = await settled(
            Promise.all([result.return(), result.close(), result.next()]),
            'cleanup after producerError',
          );
          assert.equal(after[0].done, true);
          assert.equal(after[2].done, true);
          assert.equal(input.body.locked, false);
          return;
        }

        const result = await settled(open(), 'open cursor');
        const toRead = Math.min(cfg.readBefore, rowsCount);
        for (let i = 0; i < toRead; i++) {
          const step = await settled(result.next(), `read row ${i}`);
          assert.equal(step.done, false);
        }

        if (cfg.fault === 'cancelPendingNext') {
          const { blocked } = await waitForBlockedRead(result);
          assert.equal(input.isStalled, true);
          const extras = Array.from({ length: cfg.pendingCount - 1 }, () => result.next());
          const closers = Array.from({ length: cfg.returnCount }, (_, idx) =>
            idx % 2 === 0 ? result.return() : result.close(),
          );
          const [firstDone, extraDone] = await settled(
            Promise.all([blocked, Promise.all(extras), Promise.all(closers)]),
            'cancel pending next',
          );
          assert.equal(firstDone.done, true);
          for (const r of extraDone) assert.equal(r.done, true);
          assert.equal(input.cancels, 1);
          await settled(result.close(), 'final close');
          assert.equal((await settled(result.next(), 'post-close next')).done, true);
          assert.equal(input.cancels, 1);
          assert.equal(input.body.locked, false);
          return;
        }

        if (cfg.fault === 'abortPendingNext') {
          const { blocked } = await waitForBlockedRead(result);
          assert.equal(input.isStalled, true);
          const extras = Array.from({ length: cfg.pendingCount - 1 }, () => result.next());
          controller.abort();
          const outcomes = await settled(
            Promise.allSettled([blocked, ...extras]),
            'abort pending next',
          );
          assert.equal(outcomes[0].status, 'rejected', 'blocked read must reject on abort');
          assert.ok(
            outcomes[0].reason instanceof CancelledError,
            `expected CancelledError for blocked read, got ${outcomes[0].reason}`,
          );
          for (let i = 1; i < outcomes.length; i++) {
            const o = outcomes[i];
            if (o.status === 'fulfilled') {
              assert.equal(o.value.done, true, `queued read ${i} fulfilled with non-done result`);
            } else {
              assert.ok(
                o.reason instanceof CancelledError,
                `unexpected abort error for queued read ${i}: ${o.reason}`,
              );
            }
          }
          assert.equal(
            input.cancels,
            1,
            'abort must cancel upstream exactly once before explicit cleanup',
          );
          await settled(Promise.all([result.return(), result.close()]), 'close after abort');
          assert.equal((await settled(result.next(), 'post-abort next')).done, true);
          assert.equal(input.cancels, 1);
          assert.equal(input.body.locked, false);
          return;
        }

        // overlappingReturn: race concurrent next(), return() and close() calls on a live stream.
        const pendingNexts = Array.from({ length: cfg.pendingCount }, () => result.next());
        const returns = Array.from({ length: cfg.returnCount }, (_, idx) =>
          idx % 2 === 0 ? result.return() : result.close(),
        );
        const [nextResults, returnResults] = await settled(
          Promise.all([Promise.all(pendingNexts), Promise.all(returns)]),
          'overlapping return',
        );
        for (const r of returnResults) {
          if (r !== undefined) assert.equal(r.done, true);
        }
        // Any next() queued before return() may yield a row or done:true, and nothing after close.
        for (const r of nextResults) assert.equal(typeof r.done, 'boolean');
        assert.equal((await settled(result.next(), 'post-return next')).done, true);
        assert.equal(input.body.locked, false);
      }

      try {
        await runFault();
      } finally {
        await turn();
        await turn();
        process.off('unhandledRejection', onUnhandled);
      }
      assert.deepEqual(unhandled, [], 'unhandled rejections');
      assert.equal(timers(), beforeTimers, 'leaked timer');
    },
  )
    .cover('json:cancelPendingNext', 5)
    .cover('nquads:cancelPendingNext', 5)
    .cover('json:abortPendingNext', 5)
    .cover('nquads:abortPendingNext', 5)
    .cover('json:overlappingReturn', 5)
    .cover('nquads:overlappingReturn', 5)
    .cover('json:producerError', 5)
    .cover('nquads:producerError', 5),
);
