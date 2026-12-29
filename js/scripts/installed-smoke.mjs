import assert from 'node:assert/strict';
import { Dataset } from '@sparkles-db/engine';
import { SparklesClient } from '@sparkles-db/client';
import { factory } from '@sparkles-db/common';

assert(SparklesClient && factory);
const ds = Dataset.memory();
try {
  const data = Array.from({ length: 10 }, (_, i) => `<urn:s${i}> <urn:p> "value" .`).join('\n');
  await ds.load(data, { format: 'nt' });
  assert.equal((await (await ds.select('SELECT ?s { ?s <urn:p> ?o }')).toArray()).length, 10);
  assert(await ds.ask('ASK { <urn:s9> <urn:p> ?o }'));
} finally {
  await ds.close();
}
