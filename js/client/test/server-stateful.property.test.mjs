// Run this file alone with PBT_REPLAY=tpbt2_… to reproduce a failure.
// PBT_SEED and PBT_MAX_RUNS override the deterministic CI sample.
import assert from 'node:assert/strict';
import test from 'node:test';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { fetchLocal } from '../../../ui/scripts/server-process.mjs';
import { SparklesClient, CancelledError } from '../dist/index.js';
import { binary, withLiveServer } from './fixtures/live-server.mjs';
import { Branch, graphs, graphTerm, inGraph } from './fixtures/server-model.mjs';

const step = gen.record({
  op: gen.constantFrom(
    null,
    'history',
    'insert',
    'batch',
    'refuse',
    'preview',
    'put',
    'post',
    'delete',
    'conditional',
    'race',
    'fork',
    'rename',
    'recreate',
    'abort',
    'lost',
    'feed',
  ),
  graph: gen.constantFrom(...graphs),
  branch: gen.bool(),
  index: gen.int({ min: 0, max: 31 }),
});
// A null operation lets shrinking remove even the first sixteen draws.
const sequences = gen
  .array(step, { minLength: 16, maxLength: 23 })
  .map((steps) => steps.filter((s) => s.op !== null));
const value = (i) => `<urn:s${i}> <urn:p> <urn:o${i}> .`;
const insert = (g, t) => `INSERT DATA { ${inGraph(g, t)} }`;
const contentType = 'application/n-triples';

async function checkPages(client, path, model, limit) {
  let after = model.base;
  for (;;) {
    const response = await client.request(
      `${path}/change-feed?branch=${model.name}&after=${after}&limit=${limit}`,
    );
    const page = await response.json();
    assert.equal(page.after, after);
    assert.equal(page.head.seq, model.head);
    assert.equal(page.commits.length, Math.min(limit, model.head - after));
    for (const entry of page.commits) model.checkChange(entry, ++after);
    assert.equal(page.next, after);
    assert.equal(response.headers.get('sparkles-changes-next'), String(after));
    if (!page.commits.length) return;
  }
}

// Close the connection immediately after one event, even if more arrived in the
// same TCP chunk. The next request must resume at the last *consumed* event.
async function readEvent(client, path, model, last) {
  const headers = { accept: 'text/event-stream' };
  if (last !== undefined) headers['last-event-id'] = String(last);
  const response = await client.request(`${path}/change-feed?after=0`, {
    headers,
    signal: AbortSignal.timeout(5000),
  });
  let buffer = '';
  for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
    buffer += chunk;
    const end = buffer.indexOf('\n\n');
    if (end < 0) continue;
    const event = buffer.slice(0, end);
    assert.match(event, /^event: commit$/m);
    const id = Number(/^id: (\d+)$/m.exec(event)?.[1]);
    assert.equal(id, (last ?? 0) + 1);
    model.checkChange(JSON.parse(/^data: (.+)$/m.exec(event)[1]), id);
    return id;
  }
  assert.fail('change stream ended before a commit');
}

// Ordinary remote update() rejects ifHead. Stored SPARQL updates expose the
// server's numeric precondition and evaluate it under the writer lock.
async function conditional(client, path, model, g, i, race) {
  const head = model.head;
  const writers = [`${i}a`, `${i}b`];
  for (const writer of writers) {
    const response = await client.request(`${path}/stored-queries/w${writer}`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ kind: 'update', query: insert(g, value(writer)) }),
    });
    await response.body?.cancel();
  }
  const write = async (writer) => {
    const response = await client.request(
      `${path}/stored-queries/w${writer}/run?branch=${model.name}&ifHead=${head}&receipt=true`,
      { method: 'POST' },
      false,
      (r) => r.status === 412,
    );
    if (response.status === 412) assert.match(await response.text(), /ifHead/);
    else await response.body?.cancel();
    return response.status;
  };
  const statuses = race
    ? await Promise.all(writers.map(write))
    : [await write(writers[0]), await write(writers[1])];
  assert.deepEqual(race ? statuses.slice().sort() : statuses, [200, 412]);
  model.commit([g, 'add', value(writers[statuses.indexOf(200)])]);
}

async function interrupt(ds) {
  const controller = new AbortController();
  // Use more rows than fit in one response chunk. The parser may deliver
  // buffered rows after abort, but it must fail before the stream ends.
  const values = Array.from({ length: 100 }, (_, i) => i).join(' ');
  const result = await ds.select(
    `SELECT ?x ?y WHERE { VALUES ?x { ${values} } VALUES ?y { ${values} } }`,
    {
      signal: controller.signal,
    },
  );
  try {
    assert.equal((await result.next()).done, false);
    controller.abort();
    await assert.rejects(result.toArray(), CancelledError);
  } finally {
    await result.return();
  }
}

async function loseResponse(base, name, model, g, t) {
  let sends = 0;
  const faulty = new SparklesClient(base, {
    async fetch(request) {
      sends++;
      const response = await fetchLocal(request);
      await response.body?.cancel();
      throw new Error('lost response');
    },
  });
  await assert.rejects(faulty.dataset(name, model.name).update(insert(g, t)), {
    details: { writeOutcome: 'unknown', retryable: false },
  });
  assert.equal(sends, 1);
  // The server sent headers before the fault. Reconcile through the normal
  // client's head and graph reads below, without resubmitting the update.
  model.commit([g, 'add', t]);
}

async function trial({ base, client, withDataset }, actions, cx) {
  await withDataset(async ({ name, path, main }) => {
    const branches = `${path}/branches`;
    const list = async () => (await (await client.request(branches)).json()).branches;
    const root = new Branch('main', (await list())[0].id);
    const ids = new Set([root.id]);
    let work;
    const fork = async (branch, at = root.head) => {
      const response = await client.request(branches, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ name: branch, from: 'main', at: String(at) }),
      });
      const { id } = await response.json();
      assert.ok(id && !ids.has(id));
      ids.add(id);
      work = new Branch(branch, id, root, at);
      if (at < root.head) cx.collect('historical fork');
    };
    const checkBranches = async () => {
      const live = work ? [root, work] : [root];
      const identify = ({ name, id, head }) => [name, id, head];
      assert.deepEqual((await list()).map(identify).sort(), live.map(identify).sort());
    };

    // Seed both graphs in one commit so even the first fork has a past.
    await main.batch(graphs.map((g) => insert(g, value('seed'))));
    root.commit(...graphs.map((g) => [g, 'add', value('seed')]));
    await checkBranches();
    for (const [i, { op, graph: g, branch, index }] of actions.entries()) {
      if (!work && op !== 'fork' && (branch || op === 'rename' || op === 'recreate'))
        await fork('work');
      let model = branch && work ? work : root;
      const ds = client.dataset(name, model.name);
      const t = value(i);
      switch (op) {
        case 'rename': {
          const next = work.name === 'work' ? 'renamed' : 'work';
          const response = await client.request(`${branches}/${work.name}`, {
            method: 'PATCH',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ name: next }),
          });
          assert.equal((await response.json()).id, work.id);
          work.name = next;
          model = work;
          break;
        }
        case 'fork':
        case 'recreate': {
          const old = work?.name ?? 'work';
          if (work) {
            await checkPages(client, path, work, 2);
            const response = await client.request(`${branches}/${old}?force=true`, {
              method: 'DELETE',
            });
            assert.equal(response.status, 204);
            work = undefined;
            await checkBranches();
          }
          await fork(old, op === 'fork' ? 1 + (index % root.head) : root.head);
          model = work;
          break;
        }
        case 'insert':
          await ds.update(insert(g, t));
          model.commit([g, 'add', t]);
          break;
        case 'batch':
          await ds.batch(graphs.map((graph) => insert(graph, t)));
          model.commit(...graphs.map((graph) => [graph, 'add', t]));
          break;
        case 'refuse':
          await assert.rejects(
            ds.batch([insert(g, t), 'LOAD <urn:unsupported-scheme>', insert(g, value('tail'))]),
            /LOAD/,
          );
          break;
        case 'preview': {
          const preview = await ds.previewUpdate(insert(g, t), { changes: 1 });
          assert.equal(preview.outcome, 'commit');
          assert.equal(preview.wouldCommit, true);
          assert.equal(preview.committed, false);
          assert.equal(preview.head, BigInt(model.head));
          assert.equal(preview.commit.seq, BigInt(model.head + 1));
          assert.equal(preview.commit.parent, BigInt(model.head));
          assert.deepEqual(preview.graphs, [{ graph: g || null, inserted: 1n, deleted: 0n }]);
          assert.deepEqual(preview.changes, {
            total: 1n,
            limit: 1,
            truncated: false,
            quads: [
              {
                op: '+',
                graph: g ? `<${g}>` : null,
                subject: `<urn:s${i}>`,
                predicate: '<urn:p>',
                object: `<urn:o${i}>`,
              },
            ],
          });
          break;
        }
        case 'put':
        case 'post':
          await ds.graphs[op](graphTerm(g), t, { contentType });
          model.commit([g, op === 'put' ? 'replace' : 'add', t]);
          cx.collect(`${op} ${g ? 'named' : 'default'}`);
          break;
        case 'delete':
          if (model.current.get(g).size) {
            await ds.graphs.delete(graphTerm(g));
            model.commit([g, 'replace']);
            cx.collect(g ? 'deleted named' : 'deleted default');
          }
          break;
        case 'conditional':
        case 'race':
          await conditional(client, path, model, g, i, op === 'race');
          break;
        case 'abort':
          await interrupt(ds);
          break;
        case 'lost':
          await loseResponse(base, name, model, g, t);
          break;
        case 'history':
          if (model.head > 1) await model.checkReads(ds, 1 + (index % (model.head - 1)));
          break;
        case 'feed':
          await checkPages(client, path, model, 1 + (index % 3));
          break;
      }
      await checkBranches();
      await model.checkReads(client.dataset(name, model.name));
      cx.collect(op);
    }
    for (const model of work ? [root, work] : [root]) {
      const ds = client.dataset(name, model.name);
      await model.checkReads(ds);
      if (model.head > 1) {
        await model.checkReads(ds, 1);
        cx.collect('immutable history');
      }
      await checkPages(client, path, model, 2);
    }
    if (root.head >= 2) {
      const last = await readEvent(client, path, root);
      await readEvent(client, path, root, last);
      cx.collect('reconnected');
    }
  });
}

registerProfile('live-server', { slowCaseMs: null, totalGenerationTimeoutMs: null });
test(
  'live SPARQL, graph store and change feed agree with branch history',
  { skip: !binary, timeout: 120_000 },
  async (t) => {
    await withLiveServer(t.signal, async (server) => {
      let suite = property(sequences, (actions, cx) => trial(server, actions, cx));
      // Tear extends generation to satisfy coverage. Respect a deliberately
      // smaller local sample when reproducing a seed.
      const maxRuns = 16;
      const coverage = [
        'refuse',
        'preview',
        'conditional',
        'race',
        'rename',
        'recreate',
        'put default',
        'put named',
        'post default',
        'post named',
        'batch',
        'insert',
        'historical fork',
        'deleted named',
        'deleted default',
        'immutable history',
        'abort',
        'lost',
        'reconnected',
      ];
      if (Number(process.env.PBT_MAX_RUNS ?? maxRuns) >= maxRuns) {
        for (const label of coverage) suite = suite.cover(label, 0);
      }
      const report = await suite.check({
        name: t.name,
        testFile: import.meta.filename,
        testCommand: 'node --test js/client/test/server-stateful.property.test.mjs',
        profile: 'live-server',
        failureDir: 'none',
        seed: 20261230,
        maxRuns,
        maxShrinkTrials: 80,
      });
      t.diagnostic(`Seed ${report.seed}, trials completed ${report.runs}`);
    });
  },
);
