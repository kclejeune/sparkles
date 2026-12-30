// Property tests for wire term encode/decode, binary result-batch dictionaries,
// Bindings / LazyBindings parity, and JS literal conversion in `@sparkles-db/common`.
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import test from 'node:test';
import { DataFactory as N3 } from 'n3';
import rdfDataModel from '@rdfjs/data-model';
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import {
  Bindings,
  InvalidInputError,
  LazyBindings,
  addWireTerms,
  decodeTerm,
  encodeTerm,
  factory,
  wireCells,
  wireTerms,
} from '../dist/index.js';
import {
  anyTermGen,
  areDatasetsIsomorphic,
  objectGen,
  selectResultGen,
} from './fixtures/rdf-generators.mjs';

const options = { seed: 20261230, failureDir: 'none', maxRuns: 400, timeout: 60_000 };

/** Rebuild a term using an independent RDF/JS DataFactory (`@rdfjs/data-model` or `n3`). */
function toForeignTerm(term, foreignFactory, allowDirectional = true) {
  switch (term.termType) {
    case 'NamedNode':
      return foreignFactory.namedNode(term.value);
    case 'BlankNode':
      return foreignFactory.blankNode(term.value);
    case 'Variable':
      return foreignFactory.variable(term.value);
    case 'DefaultGraph':
      return foreignFactory.defaultGraph();
    case 'Literal':
      if (term.language) {
        if (term.direction && allowDirectional)
          return foreignFactory.literal(term.value, {
            language: term.language,
            direction: term.direction,
          });
        if (term.direction)
          return factory.literal(term.value, {
            language: term.language,
            direction: term.direction,
          });
        return foreignFactory.literal(term.value, term.language);
      }
      return foreignFactory.literal(term.value, foreignFactory.namedNode(term.datatype.value));
    case 'Quad':
      return foreignFactory.quad(
        toForeignTerm(term.subject, foreignFactory, allowDirectional),
        toForeignTerm(term.predicate, foreignFactory, allowDirectional),
        toForeignTerm(term.object, foreignFactory, allowDirectional),
        toForeignTerm(term.graph, foreignFactory, allowDirectional),
      );
  }
}

propTest(
  'encodeTerm and decodeTerm preserve term equality across native and foreign factories',
  options,
  property(anyTermGen, gen.constantFrom('sparkles', 'rdfjs', 'n3'), (term, origin, cx) => {
    cx.collect(term.termType);
    if (term.termType === 'Literal') {
      if (term.direction) cx.collect('directional literal');
      else if (term.language) cx.collect('language literal');
      else cx.collect('typed literal');
    }
    const wire = encodeTerm(term);
    const jsonRoundTrip = JSON.parse(JSON.stringify(wire));
    const decoded = decodeTerm(jsonRoundTrip);
    assert.ok(decoded.equals(term), `decoded mismatch for ${term.termType}`);
    assert.ok(term.equals(decoded), `symmetric equals mismatch for ${term.termType}`);
    assert.ok(factory.fromTerm(term).equals(term));
    assert.deepEqual(encodeTerm(decoded), wire);

    // Foreign RDF/JS factories (rdfDataModel supports RDF 1.2 direction; N3 handles RDF 1.1 + RDF-star)
    const foreignFactory = origin === 'rdfjs' ? rdfDataModel : origin === 'n3' ? N3 : factory;
    const allowDirectional = origin !== 'n3';
    const foreign = toForeignTerm(term, foreignFactory, allowDirectional);
    const fromForeign = decodeTerm(encodeTerm(foreign));
    assert.ok(fromForeign.equals(term), `foreign round-trip mismatch (${origin})`);
    assert.ok(factory.fromTerm(foreign).equals(term), `fromTerm mismatch (${origin})`);
    if (term.termType === 'Quad') {
      assert.ok(factory.fromQuad(foreign).equals(term), `fromQuad mismatch (${origin})`);
    }
  })
    .cover('NamedNode', 10)
    .cover('BlankNode', 5)
    .cover('Literal', 15)
    .cover('directional literal', 3)
    .cover('Variable', 3)
    .cover('DefaultGraph', 3)
    .cover('Quad', 5),
);

/** Encode a list of RDF/JS terms into the binary wire batch format (single or continued frames). */
function buildWireFrames(terms, splitAt = terms.length) {
  const frames = [];
  const encodedMap = new Map();
  let nextId = 1;

  function makeFrame(slice) {
    const base = nextId - 1;
    let text = '';
    const entries = [[0, 0, 0, 0]]; // index 0 unused (relative slot 0)

    function ensure(term) {
      const key = JSON.stringify(encodeTerm(term));
      if (encodedMap.has(key)) return encodedMap.get(key);
      let kind, a, b, c;
      switch (term.termType) {
        case 'NamedNode':
          kind = 1;
          a = text.length;
          text += term.value;
          b = text.length;
          c = 0;
          break;
        case 'BlankNode':
          kind = 2;
          a = text.length;
          text += term.value;
          b = text.length;
          c = 0;
          break;
        case 'Literal':
          if (term.language) {
            kind = term.direction === 'ltr' ? 5 : term.direction === 'rtl' ? 6 : 4;
            a = text.length;
            text += term.value;
            b = text.length;
            text += term.language;
            c = text.length;
          } else {
            const dtId = ensure(term.datatype);
            kind = 3;
            a = text.length;
            text += term.value;
            b = text.length;
            c = dtId;
          }
          break;
        case 'DefaultGraph':
          kind = 7;
          a = 0;
          b = 0;
          c = 0;
          break;
        case 'Quad': {
          const sId = ensure(term.subject);
          const pId = ensure(term.predicate);
          const oId = ensure(term.object);
          kind = 8;
          a = sId;
          b = pId;
          c = oId;
          break;
        }
        default:
          throw new Error(`Unexpected wire term ${term.termType}`);
      }
      const id = nextId++;
      entries.push([kind, a, b, c]);
      encodedMap.set(key, id);
      return id;
    }

    const ids = slice.map(ensure);
    const data = new Uint32Array(4 + 4 * entries.length);
    data[0] = entries.length;
    data[1] = 0;
    data[2] = 0;
    data[3] = base << 1;
    for (let i = 0; i < entries.length; i++) {
      data[4 + 4 * i] = entries[i][0];
      data[4 + 4 * i + 1] = entries[i][1];
      data[4 + 4 * i + 2] = entries[i][2];
      data[4 + 4 * i + 3] = entries[i][3];
    }
    return { text, data, ids };
  }

  const first = makeFrame(terms.slice(0, splitAt));
  frames.push(first);
  if (splitAt < terms.length) frames.push(makeFrame(terms.slice(splitAt)));
  return frames;
}

propTest(
  'wireTerms, wireCells and addWireTerms decode single and continued batches identically',
  options,
  property(
    gen.array(objectGen({ allowTripleTerms: true, allowDirection: true, maxDepth: 2 }), {
      minLength: 1,
      maxLength: 12,
    }),
    gen.int({ min: 0, max: 12 }),
    (terms, splitHint) => {
      const splitAt = splitHint % (terms.length + 1);
      const frames = buildWireFrames(terms, splitAt);
      const owned = [];
      const lazyDefaultCache = [];
      const lazyCustomCache = [];
      const customFactory = {
        ...factory,
        namedNode: (v) => factory.namedNode(v),
        blankNode: (v) => factory.blankNode(v),
        literal: (...args) => factory.literal(...args),
        quad: (...args) => factory.quad(...args),
        defaultGraph: () => factory.defaultGraph(),
      };
      const allIds = [];

      for (const frame of frames) {
        const copy = (a, b) => frame.text.slice(a, b);
        addWireTerms(copy, frame.data, owned);
        const cellDefault = wireCells(copy, frame.data, undefined, lazyDefaultCache);
        const cellCustom = wireCells(copy, frame.data, customFactory, lazyCustomCache);
        for (const id of frame.ids) {
          allIds.push(id);
          assert.ok(cellDefault(id)().equals(owned[id]), 'lazy default equals owned');
          assert.ok(cellCustom(id)().equals(owned[id]), 'lazy custom equals owned');
        }
        if (frames.length === 1) {
          const singleLookup = wireTerms(frame.text, frame.data);
          for (const id of frame.ids)
            assert.ok(singleLookup(id).equals(owned[id]), 'wireTerms equals owned');
        }
      }

      assert.equal(allIds.length, terms.length);
      for (let i = 0; i < terms.length; i++) {
        assert.ok(owned[allIds[i]].equals(terms[i]), `term ${i} round-trip mismatch`);
      }
    },
  ),
);

propTest(
  'Bindings and LazyBindings agree across bound and unbound variables',
  options,
  property(selectResultGen({ maxVars: 6, maxRows: 6 }), ({ variables, rows }) => {
    const index = new Map(variables.map((v, i) => [v, i]));
    for (const entries of rows) {
      const eager = new Bindings(entries);
      const map = new Map(entries);
      const dict = [undefined];
      const cells = variables.map((name) => {
        const term = map.get(name);
        if (!term) return 0;
        dict.push(term);
        return dict.length - 1;
      });
      const lazy = new LazyBindings(variables, cells, (id) => dict[id], 0, index);
      const lazyUnindexed = new LazyBindings(variables, cells, (id) => dict[id]);

      assert.equal(lazy.size, eager.size);
      assert.equal(lazyUnindexed.size, eager.size);
      assert.ok(lazy.equals(eager));
      assert.ok(eager.equals(lazy));
      assert.ok(lazy.detach().equals(eager));
      assert.ok(lazyUnindexed.equals(eager));

      for (const name of variables) {
        const expected = eager.get(name);
        for (const key of [name, `?${name}`, `$${name}`, factory.variable(name)]) {
          const got = lazy.get(key);
          assert.equal(lazy.has(key), expected !== undefined);
          if (expected === undefined) assert.equal(got, undefined);
          else assert.ok(got.equals(expected));
        }
      }
      assert.equal(lazy.get('__absent_var__'), undefined);
      assert.deepEqual(
        [...lazy.keys()].map((v) => v.value),
        [...eager.keys()].map((v) => v.value),
      );
      assert.deepEqual(Object.keys(lazy.toObject()), Object.keys(eager.toObject()));
    }
  }),
);

propTest(
  'factory.fromJs and Literal.toJs round-trip JS primitives losslessly',
  options,
  property(
    gen.oneOf(
      gen.bool(),
      gen.int({ min: -1_000_000, max: 1_000_000 }),
      gen.int64(),
      gen.string({ maxLength: 64 }),
      gen.bytes({ maxLength: 64 }),
      gen.date({
        min: new Date('1970-01-01T00:00:00.000Z'),
        max: new Date('2100-01-01T00:00:00.000Z'),
      }),
      gen.constantFrom(Infinity, -Infinity, 0.5, -3.25, 1e-6),
    ),
    (value) => {
      const lit = factory.fromJs(value);
      const back = lit.toJs();
      if (value instanceof Uint8Array) {
        assert.ok(back instanceof Uint8Array);
        assert.deepEqual([...back], [...value]);
      } else if (value instanceof Date) {
        assert.ok(back instanceof Date);
        assert.equal(back.getTime(), value.getTime());
      } else if (typeof value === 'bigint') {
        const expected =
          value >= BigInt(Number.MIN_SAFE_INTEGER) && value <= BigInt(Number.MAX_SAFE_INTEGER)
            ? Number(value)
            : value;
        assert.equal(back, expected);
      } else {
        assert.equal(back, value);
      }
      assert.ok(decodeTerm(encodeTerm(lit)).equals(lit));
    },
  ),
);

propTest(
  'malformed wire batch references are rejected with InvalidInputError',
  { ...options, maxRuns: 200 },
  property(
    gen.constantFrom(0, 2, 3, 4, 99),
    gen.constantFrom(0, 9, 10, 255),
    (badDatatypeEntry, badKind) => {
      const text = 'urn:dtval';
      // Entry 1: NamedNode "urn:dt", Entry 2: BlankNode "val"
      const base = [4, 0, 0, 0, 0, 0, 0, 0, 1, 0, 6, 0, 2, 6, 9, 0];
      const withBadDt = Uint32Array.from([...base, 3, 6, 9, badDatatypeEntry]);
      assert.throws(
        () => addWireTerms((a, b) => text.slice(a, b), withBadDt, []),
        InvalidInputError,
      );
      assert.throws(() => wireCells((a, b) => text.slice(a, b), withBadDt)(3)(), InvalidInputError);
      const withBadKind = Uint32Array.from([2, 0, 0, 0, 0, 0, 0, 0, badKind, 0, 3, 0]);
      assert.throws(
        () => addWireTerms((a, b) => text.slice(a, b), withBadKind, []),
        InvalidInputError,
      );
    },
  ),
);

test('areDatasetsIsomorphic rejects split/collapsed blanks, graph mismatches, nested triple terms and non-isomorphic regular graphs', () => {
  const iri = (v) => factory.namedNode(v);
  const b = (v) => factory.blankNode(v);
  const l = (v) => factory.literal(v);
  const q = (s, p, o, g) => factory.quad(s, p, o, g);
  const t = (s, p, o) => factory.quad(s, p, o, factory.defaultGraph());
  const p = iri('urn:p');
  const r = iri('urn:r');

  // 1) Split vs collapsed blank-node identities.
  assert.equal(
    areDatasetsIsomorphic(
      [q(b('a'), p, l('1')), q(b('b'), p, l('2'))],
      [q(b('x'), p, l('1')), q(b('x'), p, l('2'))],
    ),
    false,
    'collapsed blank nodes must not be isomorphic to distinct blank nodes',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(b('x'), p, l('1')), q(b('x'), p, l('2'))],
      [q(b('a'), p, l('1')), q(b('b'), p, l('2'))],
    ),
    false,
    'split blank nodes must not be isomorphic to a shared blank node',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(b('a'), p, b('b')), q(b('b'), r, b('c'))],
      [q(b('a'), p, b('b')), q(b('d'), r, b('c'))],
    ),
    false,
    'connected 2-edge chain must not match two disconnected edges',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(b('a'), p, b('b')), q(b('b'), r, l('ok'))],
      [q(b('x'), p, b('y')), q(b('y'), r, l('ok'))],
    ),
    true,
    'bijective blank-node renaming should be isomorphic',
  );

  // 2) Different graph positions.
  assert.equal(
    areDatasetsIsomorphic([q(b('a'), p, l('1'))], [q(iri('urn:s'), p, l('1'), b('a'))]),
    false,
    'blank node in subject must not match blank node in graph position',
  );
  assert.equal(
    areDatasetsIsomorphic([q(iri('urn:s'), p, l('1'))], [q(iri('urn:s'), p, l('1'), iri('urn:g'))]),
    false,
    'default graph quad must not match named graph quad',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(iri('urn:s'), p, l('1'), b('g1')), q(iri('urn:s'), r, l('2'), b('g1'))],
      [q(iri('urn:s'), p, l('1'), b('g1')), q(iri('urn:s'), r, l('2'), b('g2'))],
    ),
    false,
    'shared blank graph must not match split blank graphs',
  );

  // 3) Nested RDF 1.2 triple terms.
  assert.equal(
    areDatasetsIsomorphic(
      [q(iri('urn:s'), p, t(b('a'), r, b('b')))],
      [q(iri('urn:s'), p, t(b('x'), r, b('y')))],
    ),
    true,
    'isomorphic blank-node triple terms should match',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(iri('urn:s'), p, t(b('a'), r, b('b')))],
      [q(iri('urn:s'), p, t(b('x'), r, b('x')))],
    ),
    false,
    'distinct vs self-loop blank nodes inside triple term must not match',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(b('a'), p, t(b('a'), r, l('v')))],
      [q(b('x'), p, t(b('y'), r, l('v')))],
    ),
    false,
    'shared outer/inner blank node must not match distinct blank nodes',
  );
  assert.equal(
    areDatasetsIsomorphic(
      [q(iri('urn:s'), p, t(b('a'), r, t(b('b'), p, l('v'))))],
      [q(iri('urn:s'), p, t(b('x'), r, t(b('x'), p, l('v'))))],
    ),
    false,
    'nested triple term blank-node identity mismatch must not match',
  );

  // 4) Non-isomorphic 1-regular directed graphs with identical local signatures:
  //    a single 6-cycle vs two disjoint 3-cycles.
  const edge = iri('urn:edge');
  const cycle6 = Array.from({ length: 6 }, (_, i) => q(b(`c${i}`), edge, b(`c${(i + 1) % 6}`)));
  const cycle6Relabeled = Array.from({ length: 6 }, (_, i) =>
    q(b(`z${(i * 5) % 6}`), edge, b(`z${((i + 1) * 5) % 6}`)),
  );
  const twoTriangles = [
    q(b('t0'), edge, b('t1')),
    q(b('t1'), edge, b('t2')),
    q(b('t2'), edge, b('t0')),
    q(b('u0'), edge, b('u1')),
    q(b('u1'), edge, b('u2')),
    q(b('u2'), edge, b('u0')),
  ];
  assert.equal(
    areDatasetsIsomorphic(cycle6, cycle6Relabeled),
    true,
    'relabelled 6-cycle must be isomorphic',
  );
  assert.equal(
    areDatasetsIsomorphic(cycle6, twoTriangles),
    false,
    '6-cycle and two disjoint 3-cycles have identical local signatures but are not isomorphic',
  );

  // 5) Search step budget throws diagnostically when exceeded.
  assert.throws(
    () => areDatasetsIsomorphic(cycle6, twoTriangles, { maxSteps: 1 }),
    /exceeded search budget of 1 steps/,
  );
});
