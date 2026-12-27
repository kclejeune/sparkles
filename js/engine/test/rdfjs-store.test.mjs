// The RDF/JS Stream interfaces 1.0 on `store()` and `source()`: Source, Sink and Store.
// No package publishes a suite for them, so these cases follow the specification's text
// (https://rdf.js.org/stream-spec/) member by member, with foreign terms and streams.
import { EventEmitter, once } from 'node:events';
import { Readable } from 'node:stream';
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import rdf from '@rdfjs/data-model';
import { Dataset, InvalidInputError } from '../dist/index.js';
import { streamQuads } from '../dist/terms.js';

const ex = (name) => rdf.namedNode(`http://example.org/${name}`);
const quads = [
  rdf.quad(ex('s1'), ex('p1'), ex('o1')),
  rdf.quad(ex('s1'), ex('p2'), rdf.literal('o', 'en'), ex('g1')),
  rdf.quad(ex('s2'), ex('p1'), rdf.literal('1', ex('datatype')), ex('g1')),
  rdf.quad(ex('s2'), ex('p2'), rdf.literal('o', { language: 'en', direction: 'rtl' }), ex('g2')),
];

/** Only what the Stream interface promises: an EventEmitter with `read()`. */
class MinimalStream extends EventEmitter {
  #quads;
  #error;
  #closed = false;
  constructor(quads, error) {
    super();
    this.#quads = [...quads];
    this.#error = error;
    // one quad becomes readable at a time, and `end` or `error` follows the last
    this.ready = false;
    setImmediate(() => this.#offer());
  }
  #offer() {
    if (this.#quads.length) {
      this.ready = true;
      this.emit('readable');
    } else if (!this.#closed) {
      this.#closed = true;
      if (this.#error) this.emit('error', this.#error);
      else this.emit('end');
    }
  }
  read() {
    if (!this.ready) return null;
    this.ready = false;
    setImmediate(() => this.#offer());
    return this.#quads.shift();
  }
}

/** The quads of a stream, by its `data` and `end` events. */
function collect(stream) {
  return new Promise((resolve, reject) => {
    const found = [];
    stream.on('data', (quad) => found.push(quad));
    stream.on('end', () => resolve(found));
    stream.on('error', reject);
  });
}
const same = (actual, expected) => {
  assert.equal(actual.length, expected.length);
  for (const quad of expected)
    assert(
      actual.some((other) => other.equals(quad) && quad.equals(other)),
      `missing ${JSON.stringify(quad)}`,
    );
};
async function filled(t) {
  const ds = Dataset.memory();
  t.after(() => ds.close());
  const store = ds.store();
  await once(store.import(Readable.from(quads)), 'end');
  return { ds, store };
}

describe('RDF/JS Source', () => {
  it('match gives a stream of the quads for every combination of bound terms', async (t) => {
    const { ds, store } = await filled(t);
    for (const source of [store, ds.source()])
      for (const quad of quads)
        for (let bound = 0; bound < 16; bound++) {
          const pattern = ['subject', 'predicate', 'object', 'graph'].map((position, i) =>
            bound & (1 << i) ? quad[position] : i % 2 ? null : undefined,
          );
          const expected = quads.filter((other) =>
            ['subject', 'predicate', 'object', 'graph'].every(
              (position, i) => !pattern[i] || pattern[i].equals(other[position]),
            ),
          );
          same(await collect(source.match(...pattern)), expected);
          assert.equal(await source.countQuads(...pattern), expected.length);
        }
  });
  it('match without arguments gives every quad, and a pattern without quads just ends', async (t) => {
    const { store } = await filled(t);
    same(await collect(store.match()), quads);
    same(await collect(store.match(ex('absent'))), []);
    same(await collect(store.match(null, null, null, rdf.defaultGraph())), [quads[0]]);
  });
  it('a stream is an EventEmitter whose read() gives quads, then null', async (t) => {
    const { store } = await filled(t);
    const stream = store.match();
    assert(stream instanceof EventEmitter);
    const ended = once(stream, 'end');
    const found = [];
    stream.on('readable', () => {
      for (let quad = stream.read(); quad; quad = stream.read()) found.push(quad);
    });
    await ended;
    same(found, quads);
    assert.equal(stream.read(), null);
  });
});

describe('RDF/JS Sink and Store', () => {
  it('import and remove return an EventEmitter that ends after the write', async (t) => {
    const { ds, store } = await filled(t);
    same(await ds.match().toArray(), quads);
    const removing = store.remove(Readable.from(quads.slice(0, 2)));
    assert(removing instanceof EventEmitter);
    await once(removing, 'end');
    same(await ds.match().toArray(), quads.slice(2));
  });
  it('import and remove read a stream that has only the interface of Stream', async (t) => {
    const ds = Dataset.memory();
    t.after(() => ds.close());
    const store = ds.store();
    await once(store.import(new MinimalStream(quads)), 'end');
    same(await ds.match().toArray(), quads);
    await once(store.remove(new MinimalStream(quads.slice(1))), 'end');
    same(await ds.match().toArray(), quads.slice(0, 1));
    await once(store.import(new MinimalStream([])), 'end');
    assert.equal(await ds.count(), 1n);
  });
  it('an error of the input stream is emitted, and nothing of it is stored', async (t) => {
    const ds = Dataset.memory();
    t.after(() => ds.close());
    const failure = new Error('the producer failed');
    const input = Readable.from(
      (function* () {
        yield quads[0];
        throw failure;
      })(),
    );
    for (const stream of [new MinimalStream(quads, failure), input]) {
      const [error] = await once(ds.store().import(stream).once('end', assert.fail), 'error');
      assert.equal(error, failure);
      assert.equal(await ds.count(), 0n);
    }
  });
  it('removeMatches removes the quads that match gives for the same pattern', async (t) => {
    const { ds, store } = await filled(t);
    await once(store.removeMatches(ex('s2'), null, null, ex('g1')), 'end');
    same(await ds.match().toArray(), [quads[0], quads[1], quads[3]]);
    await once(store.removeMatches(), 'end');
    assert.equal(await ds.count(), 0n);
  });
  it('deleteGraph takes a graph term or the IRI of a graph', async (t) => {
    const { ds, store } = await filled(t);
    await once(store.deleteGraph('http://example.org/g1'), 'end');
    same(await ds.match().toArray(), [quads[0], quads[3]]);
    await once(store.deleteGraph(ex('g2')), 'end');
    same(await ds.match().toArray(), [quads[0]]);
    await once(store.deleteGraph(rdf.defaultGraph()), 'end');
    assert.equal(await ds.count(), 0n);
  });
  it('an invalid graph name is reported by an error event', async (t) => {
    const { ds, store } = await filled(t);
    const [error] = await once(store.deleteGraph('not an IRI').once('end', assert.fail), 'error');
    assert(error instanceof InvalidInputError);
    assert.equal(await ds.count(), 4n);
  });
});

describe('the listeners on an input stream', () => {
  const listeners = (stream) =>
    ['readable', 'end', 'error'].map((event) => stream.listenerCount(event));
  /** A stream that stays silent until the test makes it emit. */
  class SilentStream extends EventEmitter {
    reads = 0;
    read() {
      this.reads += 1;
      return null;
    }
  }
  const done = { done: true, value: undefined };

  for (const how of ['return', 'close']) {
    const cancel = (input) =>
      how === 'close' ? input.close() : input.quads[Symbol.asyncIterator]().return();
    it(`${how}() before the first read removes them`, async () => {
      const stream = new SilentStream();
      const input = streamQuads(stream);
      assert.deepEqual(listeners(stream), [1, 1, 1]);
      await cancel(input);
      assert.deepEqual(listeners(stream), [0, 0, 0]);
      assert.deepEqual(await input.quads.next(), done);
      assert.equal(stream.reads, 0);
      await cancel(input);
    });
    it(`${how}() during a read removes them and ends the read`, { timeout: 10_000 }, async () => {
      const stream = new SilentStream();
      const input = streamQuads(stream);
      const pending = [input.quads.next(), input.quads.next()];
      await new Promise(setImmediate);
      assert.equal(stream.reads, 2);
      await cancel(input);
      assert.deepEqual(listeners(stream), [0, 0, 0]);
      assert.deepEqual(await Promise.all(pending), [done, done]);
      assert.equal(stream.reads, 2);
    });
  }
  it('the end, an error and leaving a loop remove them', async () => {
    const ended = new MinimalStream(quads);
    const found = [];
    for await (const quad of streamQuads(ended).quads) found.push(quad);
    same(found, quads);
    assert.deepEqual(listeners(ended), [0, 0, 0]);

    const failure = new Error('the producer failed');
    const failing = new MinimalStream([], failure);
    await assert.rejects(streamQuads(failing).quads.next(), failure);
    assert.deepEqual(listeners(failing), [0, 0, 0]);

    const left = new MinimalStream(quads);
    for await (const _ of streamQuads(left).quads) break;
    assert.deepEqual(listeners(left), [0, 0, 0]);
  });
  it('a write that is refused before its first read removes them', async () => {
    const ds = Dataset.memory();
    const store = ds.store();
    ds.close();
    for (const write of [store.import, store.remove]) {
      const stream = new SilentStream();
      await once(write.call(store, stream).once('end', assert.fail), 'error');
      assert.deepEqual(listeners(stream), [0, 0, 0]);
    }
  });
  it('a write that fails on a quad removes them', async (t) => {
    const ds = Dataset.memory();
    t.after(() => ds.close());
    const store = ds.store();
    for (const write of [store.import, store.remove]) {
      const stream = new MinimalStream([{ subject: ex('s') }, ...quads]);
      await once(write.call(store, stream).once('end', assert.fail), 'error');
      assert.deepEqual(listeners(stream), [0, 0, 0]);
    }
    assert.equal(await ds.count(), 0n);
  });
});
