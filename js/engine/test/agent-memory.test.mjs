import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { ConflictError, Dataset, InvalidInputError, NotFoundError } from '../dist/index.js';

const pack = JSON.parse(
  readFileSync(new URL('../../../testsuite/memory/demo21-core.json', import.meta.url), 'utf8'),
);

test('Demo 2.1 embedded memory replay', async () => {
  const ds = Dataset.memory();
  try {
    await ds.update(pack.setup);
    const memory = ds.agentMemory;
    const links = await memory.linkEntities(pack.link);
    assert.equal(links.mentions[0].verdict, 'exact');
    await assert.rejects(memory.shapeTemplate({ ...pack.template, values: {} }), InvalidInputError);
    await assert.rejects(
      memory.shapeTemplate({ shapesGraph: 'urn:e4:missing' }),
      (e) => e instanceof NotFoundError && e.details.code === 'template-unavailable',
    );
    await assert.rejects(memory.recall(pack.recall, { signal: AbortSignal.abort() }));
    await ds.branches.create('trial');
    const trial = await memory.shapeTemplate({ ...pack.template, branch: 'trial' });
    assert.equal(trial.assertion.branch, 'trial');
    await memory.assertFacts({ ...trial.assertion, dryRun: false, idempotencyKey: 'trial' });
    assert.ok((await memory.recall({ ...pack.recall, branch: 'trial' })).citations.length);
    const { assertion } = await memory.shapeTemplate(pack.template);
    assert.ok(assertion.facts.some((f) => f.p === pack.expected.p && f.o === pack.expected.o));
    const draft = { ...assertion, idempotencyKey: pack.key };
    const preview = await memory.assertFacts(draft);
    assert.equal(preview.committed, false);
    assert.deepEqual((await memory.recall(pack.recall)).citations, []);
    const write = { ...draft, dryRun: false };
    const receipt = await memory.assertFacts({ ...write, ifHead: preview.head });
    assert.equal(receipt.committed, true);
    assert.equal(receipt.activity, preview.activity);
    const retry = await memory.assertFacts(write);
    assert.equal(retry.alreadyApplied, true);
    assert.equal(retry.activity, receipt.activity);
    const recall = await memory.recall(pack.recall);
    assert.equal(recall.commit, receipt.commit);
    assert.ok(recall.citations.some((c) => c.reifier));
    assert.ok(recall.entities.some((e) => e.facts.some((f) => f.o === pack.expected.o)));
    const entity = assertion.facts[0].s;
    const timeline = await memory.entityTimeline({ entity });
    assert.equal(timeline.commit, receipt.commit);
    assert.ok(timeline.entries.length);
    assert.ok(timeline.entries.every((e) => e.kind === 'fact' && e.state === 'asserted'));
    assert.deepEqual((await memory.entityTimeline({ entity, atCommit: 1n })).entries, []);
  } finally {
    await ds.close();
  }
});

test('historical memory reads reject their own manual transaction', async () => {
  const ds = Dataset.memory();
  try {
    await ds.update(pack.setup);
    const memory = ds.agentMemory;
    const tx = await ds.beginTransaction();
    try {
      for (const selector of [{ at: 'time:2026-01-01T00:00:00Z' }, { atCommit: 1n }]) {
        await assert.rejects(memory.recall({ ...pack.recall, ...selector }), ConflictError);
        await assert.rejects(memory.linkEntities({ ...pack.link, ...selector }), ConflictError);
      }
    } finally {
      await tx.rollback();
    }
    assert.equal(Number((await memory.recall({ ...pack.recall, atCommit: 1n })).commit), 1);
    assert.equal(Number((await memory.linkEntities({ ...pack.link, atCommit: 1n })).commit), 1);
  } finally {
    await ds.close();
  }
});
