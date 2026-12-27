// Holds the native datasets of rdfjs-dataset.test.mjs and answers one request at a time.
import { workerData } from 'node:worker_threads';
import { Dataset, decodeTerm, encodeTerm } from '../dist/index.js';

const { port, signal } = workerData;
const datasets = [];
const encodeAll = async (quads) => {
  const all = [];
  for await (const quad of quads) all.push(encodeTerm(quad));
  return all;
};
const operations = {
  create: () => datasets.push(Dataset.memory()) - 1,
  add: (ds, quad) => ds.add(decodeTerm(quad)),
  delete: (ds, quad) => ds.delete(decodeTerm(quad)),
  has: (ds, quad) => ds.has(decodeTerm(quad)),
  size: async (ds) => Number(await ds.count()),
  match: (ds, terms) => encodeAll(ds.match(...terms.map((term) => term && decodeTerm(term)))),
  close: () => Promise.all(datasets.map((ds) => ds.close())).then(() => undefined),
};
port.on('message', async ({ operation, dataset, argument }) => {
  let answer;
  try {
    answer = { value: await operations[operation](datasets[dataset], argument) };
  } catch (error) {
    answer = { error: `${error.name}: ${error.message}` };
  }
  port.postMessage(answer);
  Atomics.store(signal, 0, 1);
  Atomics.notify(signal, 0);
});
