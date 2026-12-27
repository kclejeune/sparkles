// Random sequences of calls on datasets, transactions, cursors, catalogs and backups agree
// with a model of plain sets. The addon is a stand-in in JavaScript, so that these tests need
// no Rust build and choose when each native answer arrives.
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { propTest } from '@anomaly/tear/pbt/node';
import { agreesWithModel } from './fixtures/stateful-model.mjs';

const addon = fileURLToPath(new URL('./fixtures/memory-addon.cjs', import.meta.url));
process.env.SPARKLES_NODE_NATIVE = addon;
const { control } = createRequire(import.meta.url)(addon);
const engine = await import('../dist/index.js');

let answers = 0;
propTest(
  'calls agree with a model and leave nothing open',
  { seed: 20261227, failureDir: 'none', maxRuns: 600, timeout: 120_000 },
  agreesWithModel({
    engine,
    steps: 40,
    kind: 'mem',
    openCatalog() {
      control.reset();
      answers = 0;
      // the native answers take a varying number of promise steps
      control.wait = async () => {
        for (let i = [0, 3, 1, 7, 2][answers++ % 5]; i > 0; i--) await null;
      };
      return engine.Catalog.memory();
    },
    openRepository: () => engine.Repository.open({ name: 'r', type: 'fs', path: 'unused' }),
    leaks: () => assert.deepEqual(control.open(), { results: 0, datasets: 0 }, 'open handles'),
  })
    .cover('commit of a transaction', 5)
    .cover('rollback of a transaction', 5)
    .cover('abort of a transaction', 5)
    .cover('row of a cursor', 20)
    .cover('cursor of an ended owner', 5)
    .cover('close', 20)
    .cover('restore', 5),
);
