// The RDF/JS DatasetCore suite that @rdfjs/dataset publishes for other implementations,
// unchanged. DatasetCore is synchronous and the engine's Dataset is asynchronous, so the
// adapter below runs the engine in a worker and blocks this thread for each answer. Every
// add, delete, has, match and size is the native engine's own, and nothing is cached here.
import assert from 'node:assert/strict';
import { after, describe, it } from 'node:test';
import { MessageChannel, Worker, receiveMessageOnPort } from 'node:worker_threads';
import rdf from '@rdfjs/data-model';
import runTests from '@rdfjs/dataset/test/index.js';
import { decodeTerm, encodeTerm } from '../dist/index.js';

const signal = new Int32Array(new SharedArrayBuffer(4));
const { port1, port2 } = new MessageChannel();
const worker = new Worker(new URL('./rdfjs-dataset-worker.mjs', import.meta.url), {
  workerData: { port: port2, signal },
  transferList: [port2],
});

function call(operation, dataset, argument) {
  Atomics.store(signal, 0, 0);
  port1.postMessage({ operation, dataset, argument });
  if (Atomics.wait(signal, 0, 0, 30_000) === 'timed-out')
    throw new Error(`the engine did not answer ${operation}`);
  const { value, error } = receiveMessageOnPort(port1).message;
  if (error !== undefined) throw new Error(error);
  return value;
}

class SyncDataset {
  #id = call('create');
  constructor(quads = []) {
    for (const quad of quads) this.add(quad);
  }
  get size() {
    return call('size', this.#id);
  }
  add(quad) {
    call('add', this.#id, encodeTerm(quad));
    return this;
  }
  delete(quad) {
    call('delete', this.#id, encodeTerm(quad));
    return this;
  }
  has(quad) {
    return call('has', this.#id, encodeTerm(quad));
  }
  match(...terms) {
    return new SyncDataset(this.#quads(terms));
  }
  [Symbol.iterator]() {
    return this.#quads([])[Symbol.iterator]();
  }
  #quads(terms) {
    const pattern = terms.map((term) => (term ? encodeTerm(term) : null));
    return call('match', this.#id, pattern).map((quad) => decodeTerm(quad));
  }
}

// The cases that the engine's documented contract answers differently, each with its reason.
const excluded = new Map([
  [
    'should support Quads with Blank Nodes',
    'a blank node of another factory names a new node in each write, as SPARQL Update and ' +
      'the RDF syntaxes do, so only a node read from the dataset finds the stored quad',
  ],
  [
    'should support Quads having a Quad as subject',
    'RDF 1.2 allows a triple term as an object only, and the engine refuses it as a subject',
  ],
]);
const seen = new Set();
const checked = (name, run) => {
  const skip = excluded.get(name);
  if (skip) seen.add(name);
  return it(name, { skip }, run);
};

describe('@rdfjs/dataset suite', () => {
  after(async () => {
    call('close');
    port1.close();
    await worker.terminate();
  });
  runTests({
    factory: { dataset: (quads) => new SyncDataset(quads) },
    mocha: { describe, it: checked },
  });
  it('the engine answers the excluded cases as it documents', () => {
    assert.deepEqual([...seen], [...excluded.keys()], 'an excluded case is gone upstream');
    const ex = (name) => rdf.namedNode(`http://example.org/${name}`);
    const blank = rdf.quad(ex('s'), ex('p'), rdf.blankNode());
    const dataset = new SyncDataset([blank]);
    assert.equal(dataset.size, 1);
    assert.equal(dataset.has(blank), false);
    const [stored] = dataset;
    assert.equal(stored.object.termType, 'BlankNode');
    assert.equal(dataset.has(stored), true);
    assert.equal(dataset.delete(stored).size, 0);
    assert.throws(
      () => dataset.add(rdf.quad(blank, ex('p'), ex('o'))),
      /subject and graph must be an IRI or blank node/,
    );
  });
});
