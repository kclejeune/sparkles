// Property tests for streaming native RDF `parse()` and `serialize()` in `@sparkles-db/engine`
// (`js/engine/src/rdf.ts`), covering round-trip isomorphism, byte-chunk splits, codecs,
// N3 oracle agreement and fault injection.
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import { Parser as N3Parser, Writer as N3Writer } from 'n3';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import { InvalidInputError, RdfSyntaxError, factory, parse, serialize } from '../dist/index.js';
import {
  XSD,
  areDatasetsIsomorphic,
  asciiBlankLabelGen,
  chunkPlanGen,
  chunkedStream,
  formatNQuadsDoc,
  partitionBytes,
  quadGen,
} from '../../common/test/fixtures/rdf-generators.mjs';

registerProfile('native-rdf', { slowCaseMs: null, totalGenerationTimeoutMs: null });
const options = {
  seed: 20261230,
  failureDir: 'none',
  maxRuns: 32,
  profile: 'native-rdf',
  timeout: 120_000,
};

const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: true });
const turn = () => new Promise((resolve) => setImmediate(resolve));
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;

async function settled(promise, what, ms = 10_000) {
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

async function readStreamBytes(stream) {
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

async function readAll(iter) {
  const rows = [];
  for await (const row of iter) rows.push(row);
  return rows;
}

function asyncChunks(chunks, asyncYield = false) {
  return {
    async *[Symbol.asyncIterator]() {
      for (const c of chunks) {
        if (asyncYield) await turn();
        yield c;
      }
    },
  };
}

// ----------------------------------------- RDF 1.2 dataset round-trip & chunk invariance ----

propTest(
  'native serialize -> parse round-trip preserves dataset isomorphism across chunk splits and codecs',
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
    gen.constantFrom('nq', 'trig'),
    gen.constantFrom('bytes', 'stream', 'asyncBytes', 'stringChunks'),
    gen.constantFrom(undefined, 'gzip', 'zstd', 'brotli'),
    chunkPlanGen,
    async (quads, format, inputKind, compression, plan, cx) => {
      cx.collect(format);
      cx.collect(compression ?? 'plain');
      cx.collect(plan.strategy);

      // Feed quads through an async generator to exercise incremental serialization.
      const quadSource = {
        async *[Symbol.asyncIterator]() {
          for (const q of quads) {
            await turn();
            yield q;
          }
        },
      };
      const serialized = await settled(
        readStreamBytes(serialize(quadSource, { format, compression })),
        'serialize',
      );

      // Single-chunk baseline.
      const single = await settled(
        readAll(parse(serialized, { format, compression })),
        'parse single',
      );
      assert.ok(
        areDatasetsIsomorphic(quads, single),
        `${format}/${compression ?? 'plain'} single-chunk round-trip broke isomorphism`,
      );

      // Arbitrary byte-chunk partition (including 1-byte and mid-UTF-8 cuts).
      const chunks = partitionBytes(serialized, plan);
      let input;
      if (inputKind === 'bytes') {
        input = serialized;
      } else if (inputKind === 'stream') {
        input = chunkedStream(chunks, { asyncYield: true }).body;
      } else if (inputKind === 'stringChunks' && compression === undefined) {
        const text = decoder.decode(serialized);
        const parts = [];
        const step = Math.max(1, Math.floor(text.length / 7));
        for (let i = 0; i < text.length;) {
          let end = Math.min(text.length, i + step);
          if (end < text.length && (text.charCodeAt(end - 1) & 0xfc00) === 0xd800) end--;
          parts.push(text.slice(i, end));
          i = end;
        }
        input = asyncChunks(parts, true);
      } else {
        input = asyncChunks(chunks, true);
      }

      const chunked = await settled(
        readAll(parse(input, { format, compression })),
        'parse chunked',
      );
      assert.equal(chunked.length, single.length, 'chunked vs single quad count');
      assert.ok(
        areDatasetsIsomorphic(single, chunked),
        `${format}/${compression ?? 'plain'} chunked vs single mismatch`,
      );
      assert.ok(
        areDatasetsIsomorphic(quads, chunked),
        `${format}/${compression ?? 'plain'} chunked round-trip broke isomorphism`,
      );
    },
  )
    .cover('nq', 10)
    .cover('trig', 10)
    .cover('gzip', 3)
    .cover('zstd', 3)
    .cover('brotli', 3),
);

// ---------------------------- RDF 1.1 triple syntaxes (nt, ttl, rdfxml, jsonld) + N3 oracle

// XML 1.0 forbids C0 controls other than \t, \n, \r, and RDF/XML requires predicate IRIs
// with valid XML NCName local names.
const xmlSafeIri = gen.constantFrom(
  'http://example.org/ns#a',
  'http://example.org/ns#b',
  'http://example.org/ns#p1',
  'http://example.org/ns#p2',
  'https://example.test/vocab/item_1',
  'https://example.test/vocab/rel_é',
);
const xmlSafeText = gen.constantFrom(
  '',
  'plain',
  'quote " and \' and \\',
  'tabs\tand\nlines\r\n',
  'latin é ü ß',
  'arabic مرحبا',
  'snow ☃ €',
  'astral 😀 𐐀',
  '<xml>&amp;cdata</xml>',
);
const xmlSafeLiteral = gen.oneOf(
  xmlSafeText.map((v) => factory.literal(v)),
  gen
    .tuple(xmlSafeText, gen.constantFrom('en', 'fr', 'en-us', 'ar'))
    .map(([v, lang]) => factory.literal(v, lang)),
  gen
    .tuple(
      gen.constantFrom('42', 'true', '1.5', 'custom ☃'),
      gen.constantFrom(
        XSD + 'integer',
        XSD + 'boolean',
        XSD + 'double',
        'http://example.org/ns#dt',
      ),
    )
    .map(([v, dt]) => factory.literal(v, factory.namedNode(dt))),
);
const rdf11TripleGen = gen
  .tuple(
    gen.oneOf(
      xmlSafeIri.map((v) => factory.namedNode(v)),
      asciiBlankLabelGen.map((v) => factory.blankNode(v)),
    ),
    xmlSafeIri.map((v) => factory.namedNode(v)),
    gen.oneOf(
      xmlSafeIri.map((v) => factory.namedNode(v)),
      asciiBlankLabelGen.map((v) => factory.blankNode(v)),
      xmlSafeLiteral,
    ),
  )
  .map(([s, p, o]) => factory.quad(s, p, o, factory.defaultGraph()));

propTest(
  'native serialize/parse round-trip agrees across nt, ttl, rdfxml, jsonld and N3 oracle',
  { ...options, maxRuns: 24 },
  property(
    gen.array(rdf11TripleGen, { minLength: 0, maxLength: 8 }),
    gen.constantFrom('nt', 'ttl', 'rdfxml', 'jsonld'),
    chunkPlanGen,
    async (triples, format, plan, cx) => {
      cx.collect(format);
      const serialized = await settled(
        readStreamBytes(serialize(triples, { format })),
        `ser ${format}`,
      );
      const stream = chunkedStream(partitionBytes(serialized, plan), { asyncYield: true });
      const parsed = await settled(readAll(parse(stream.body, { format })), `parse ${format}`);
      assert.equal(stream.body.locked, false);
      assert.ok(
        areDatasetsIsomorphic(triples, parsed),
        `${format} round-trip broke RDF graph isomorphism`,
      );

      // Cross-check with N3.js as an independent RDF 1.1 oracle on N-Triples & Turtle.
      if (format === 'nt' || format === 'ttl') {
        const n3Fmt = format === 'nt' ? 'N-Triples' : 'Turtle';
        const n3Parsed = new N3Parser({ format: n3Fmt })
          .parse(decoder.decode(serialized))
          .map((q) => factory.fromQuad(q));
        assert.ok(
          areDatasetsIsomorphic(triples, n3Parsed),
          `N3 oracle disagreed with native ${format} serializer`,
        );

        const writer = new N3Writer({ format: 'N-Triples' });
        for (const q of triples) writer.addQuad(q);
        const n3Text = await new Promise((resolve, reject) =>
          writer.end((err, res) => (err ? reject(err) : resolve(res))),
        );
        const nativeFromN3 = await settled(
          readAll(
            parse(asyncChunks(partitionBytes(encoder.encode(n3Text), plan)), { format: 'nt' }),
          ),
          'native parse of N3 output',
        );
        assert.ok(
          areDatasetsIsomorphic(triples, nativeFromN3),
          'native parser disagreed with N3 Writer output',
        );
      }
    },
  )
    .cover('nt', 4)
    .cover('ttl', 4)
    .cover('rdfxml', 4)
    .cover('jsonld', 4),
);

// ---------------------------------------------- Fault injection on native parse & serialize

propTest(
  'native parse and serialize handle truncation, bad UTF-8, cancellation, overlapping return and producer errors cleanly',
  options,
  property(
    gen.array(
      quadGen({ allowNamedGraph: true, allowTripleTerms: true, allowDirection: true, maxDepth: 1 }),
      { minLength: 1, maxLength: 5 },
    ),
    gen.record({
      fault: gen.constantFrom(
        'truncatedNq',
        'badUtf8',
        'parseCancelPending',
        'parseAbortPending',
        'parseProducerError',
        'serializeCancelPending',
        'serializeAbortPending',
        'serializeProducerError',
      ),
      cutRatio: gen.int({ min: 0, max: 999 }),
      pendingCount: gen.int({ min: 1, max: 3 }),
      returnCount: gen.int({ min: 2, max: 3 }),
    }),
    chunkPlanGen,
    async (quads, cfg, plan, cx) => {
      const unhandled = [];
      const onUnhandled = (e) => unhandled.push(e);
      process.on('unhandledRejection', onUnhandled);
      const beforeTimers = timers();

      async function runFault() {
        cx.collect(cfg.fault);
        if (cfg.fault === 'truncatedNq' || cfg.fault === 'badUtf8') {
          const doc = formatNQuadsDoc(quads, { mode: 'standard', trailingNewline: false });
          const raw = encoder.encode(doc);
          let corrupted;
          if (cfg.fault === 'truncatedNq') {
            const lastNl = raw.lastIndexOf(0x0a);
            const lineStart = lastNl + 1;
            const lineLen = raw.length - lineStart;
            let cut = Math.min(
              lineStart + 1 + (cfg.cutRatio % Math.max(1, lineLen - 1)),
              raw.length - 1,
            );
            while (cut > lineStart + 1 && (raw[cut - 1] === 0x2e || raw[cut - 1] === 0x20)) cut--;
            corrupted = raw.subarray(0, cut);
          } else {
            const at = cfg.cutRatio % (raw.length + 1);
            corrupted = new Uint8Array(raw.length + 2);
            corrupted.set(raw.subarray(0, at), 0);
            corrupted.set([0xc3, 0x28], at);
            corrupted.set(raw.subarray(at), at + 2);
          }
          const stream = chunkedStream(partitionBytes(corrupted, plan), { asyncYield: true });
          await settled(
            assert.rejects(
              readAll(parse(stream.body, { format: 'nq' })),
              (err) => err instanceof RdfSyntaxError || err instanceof InvalidInputError,
            ),
            cfg.fault,
          );
          assert.equal(stream.body.locked, false, 'Web stream reader lock leaked');
          return;
        }

        if (cfg.fault === 'parseCancelPending' || cfg.fault === 'parseAbortPending') {
          const firstLine = formatNQuadsDoc([quads[0]], { trailingNewline: true });
          let returned = 0;
          let sent = false;
          const stalledSource = {
            [Symbol.asyncIterator]() {
              return {
                next() {
                  if (!sent) {
                    sent = true;
                    return Promise.resolve({ done: false, value: firstLine });
                  }
                  return new Promise(() => {});
                },
                return() {
                  returned++;
                  return new Promise(() => {});
                },
              };
            },
          };
          const ctl = new AbortController();
          const reason = new Error('stop parse');
          const it = parse(stalledSource, { format: 'nq', signal: ctl.signal });
          const first = await settled(it.next(), 'first parsed quad');
          assert.equal(first.done, false);

          const pending = Array.from({ length: cfg.pendingCount }, () => it.next());
          await turn();
          if (cfg.fault === 'parseCancelPending') {
            const returns = Array.from({ length: cfg.returnCount }, () => it.return());
            const [nextRes, retRes] = await settled(
              Promise.all([Promise.all(pending), Promise.all(returns)]),
              'overlapping parse return',
            );
            for (const r of nextRes) assert.equal(r.done, true);
            for (const r of retRes) assert.equal(r.done, true);
          } else {
            ctl.abort(reason);
            const outcomes = await settled(Promise.allSettled(pending), 'abort pending parse');
            assert.ok(
              outcomes.some((o) => o.status === 'rejected' && o.reason === reason),
              'expected abort reason to propagate',
            );
            await settled(Promise.all([it.return(), it.return()]), 'post-abort parse return');
          }
          assert.equal((await settled(it.next(), 'post-close parse next')).done, true);
          assert.equal(returned, 1, 'producer return() should be invoked once');
          return;
        }

        if (cfg.fault === 'parseProducerError') {
          const boom = new Error('parse producer exploded');
          const firstLine = formatNQuadsDoc([quads[0]], { trailingNewline: true });
          const failing = {
            async *[Symbol.asyncIterator]() {
              if (cfg.cutRatio % 2 === 0) {
                await turn();
                yield firstLine;
              }
              await turn();
              throw boom;
            },
          };
          await settled(
            assert.rejects(readAll(parse(failing, { format: 'nq' })), (e) => e === boom),
            'parseProducerError',
          );
          return;
        }

        if (cfg.fault === 'serializeCancelPending' || cfg.fault === 'serializeAbortPending') {
          let returned = 0;
          let sent = false;
          const stalledQuads = {
            [Symbol.asyncIterator]() {
              return {
                next() {
                  if (!sent) {
                    sent = true;
                    return Promise.resolve({ done: false, value: quads[0] });
                  }
                  return new Promise(() => {});
                },
                return() {
                  returned++;
                  return new Promise(() => {});
                },
              };
            },
          };
          const ctl = new AbortController();
          const reason = new Error('stop serialize');
          const reader = serialize(stalledQuads, { format: 'nq', signal: ctl.signal }).getReader();
          const first = await settled(reader.read(), 'first serialized chunk');
          assert.equal(first.done, false);

          const pending = reader.read();
          await turn();
          if (cfg.fault === 'serializeCancelPending') {
            await settled(Promise.all([reader.cancel(), reader.cancel()]), 'overlapping cancel');
            assert.equal((await settled(pending, 'cancelled pending read')).done, true);
          } else {
            ctl.abort(reason);
            await settled(
              assert.rejects(pending, (e) => e === reason),
              'aborted serialize read',
            );
            await settled(
              reader.cancel().catch(() => {}),
              'post-abort cancel',
            );
          }
          assert.equal(returned, 1, 'quad producer return() should be invoked once');
          return;
        }

        // serializeProducerError
        const boom = new Error('serialize producer exploded');
        const failingQuads = {
          async *[Symbol.asyncIterator]() {
            if (cfg.cutRatio % 2 === 0) {
              await turn();
              yield quads[0];
            }
            await turn();
            throw boom;
          },
        };
        await settled(
          assert.rejects(
            readStreamBytes(serialize(failingQuads, { format: 'nq' })),
            (e) => e === boom,
          ),
          'serializeProducerError',
        );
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
    .cover('truncatedNq', 2)
    .cover('badUtf8', 2)
    .cover('parseCancelPending', 2)
    .cover('serializeCancelPending', 2),
);
