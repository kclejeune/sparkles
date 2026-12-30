// The sequences of `stateful.property.test.mjs` over the native addon, with a catalog
// and a repository on disk. They are fewer, since restores and backups reach the disk.
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import { mkdtemp, realpath, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import { agreesWithModel } from './fixtures/stateful-model.mjs';
import * as engine from '../dist/index.js';

// a busy disk makes a commit slow, which is no failure
registerProfile('disk', { slowCaseMs: null, totalGenerationTimeoutMs: null });
let directory;
propTest(
  'native calls agree with a model',
  {
    seed: 20261227,
    failureDir: 'none',
    maxRuns: 12,
    maxShrinkTrials: 100,
    profile: 'disk',
    timeout: 300_000,
  },
  agreesWithModel({
    engine,
    steps: 40,
    kind: 'mem',
    async openCatalog() {
      directory = await realpath(await mkdtemp(join(tmpdir(), 'sparkles-stateful-')));
      return engine.Catalog.open(join(directory, 'catalog'));
    },
    openRepository: () =>
      engine.Repository.open({ name: 'r', type: 'fs', path: join(directory, 'backups') }),
    clean: () => rm(directory, { recursive: true, force: true }),
  }),
);
