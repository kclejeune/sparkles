// Calls keep the options that they were called with when the caller changes its object
// meanwhile. `options.property.test.mjs` tries every call; these are its plainest cases. The
// addon is a stand-in in JavaScript.

import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const addon = fileURLToPath(new URL('./fixtures/memory-addon.cjs', import.meta.url));
process.env.SPARKLES_NODE_NATIVE = addon;
const { control } = createRequire(import.meta.url)(addon);
const { Catalog, Dataset, Repository } = await import('../dist/index.js');

const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
const turn = () => new Promise((resolve) => setImmediate(resolve));

for (const [name, start] of Object.entries({
  'ds.update': ({ ds }, o) => ds.update(UPDATE, o),
  'ds.waitForCommit': ({ ds }, o) => ds.waitForCommit(1, o),
  'ds.dumpToString': ({ ds }, o) => ds.dumpToString(o),
  'ds.algorithms.run': ({ ds }, o) => ds.algorithms.run({ algorithm: 'pageRank' }, o),
  'tx.update': ({ tx }, o) => tx.update(UPDATE, o),
  'catalog.restore': ({ catalog, repository }, o) =>
    catalog.restore(repository, 'saved', 'made', o),
  'catalog.runPolicy': ({ catalog }, o) => catalog.runPolicy({ name: 'p', repository: 'r' }, o),
  'repository.list': ({ repository }, o) => repository.list(o),
}))
  test(`${name} keeps the signal that it was called with`, async () => {
    control.reset();
    control.wait = turn;
    const catalog = Catalog.memory();
    const ds = await catalog.create('d');
    const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
    await ds.backups(repository).create('saved');
    const tx = name.startsWith('tx') ? await ds.beginTransaction() : undefined;
    const controller = new AbortController();
    const options = { signal: controller.signal };
    const running = start({ catalog, ds, repository, tx }, options);
    // the caller reuses its object for another call, and then stops this one
    options.signal = new AbortController().signal;
    controller.abort(new Error('stopped'));
    await assert.rejects(running, { message: 'stopped' });
    await tx?.rollback();
    await catalog.close();
    await repository.close();
  });

test('a queued transaction update keeps the options that it was called with', async () => {
  control.reset();
  control.wait = turn;
  const ds = Dataset.memory();
  const tx = await ds.beginTransaction();
  const first = tx.update(UPDATE);
  const options = { baseIri: 'urn:first' };
  const second = tx.update(UPDATE, options);
  options.baseIri = 'urn:second';
  await Promise.all([first, second]);
  const sent = control.log.filter(([call]) => call === 'NativeTransaction.update');
  assert.equal(JSON.parse(sent[1][2]).baseIri, 'urn:first');
  await tx.rollback();
  await ds.close();
});
