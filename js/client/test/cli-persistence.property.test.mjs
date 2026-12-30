// Run with mise run node:test:client. Tear honors PBT_SEED, PBT_MAX_RUNS and
// PBT_REPLAY (select the failing property with the reported --test-name-pattern).
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import { withCli } from './fixtures/cli.mjs';

const binary = process.env.SPARKLES_CLIENT_TEST_SERVER_BIN;
const cliTest = binary ? propTest : propTest.skip;
registerProfile('cli', { slowCaseMs: null, totalGenerationTimeoutMs: null });
const options = {
  profile: 'cli',
  seed: 20261230,
  maxRuns: 8,
  maxShrinkTrials: 10,
  failureDir: 'none',
  timeout: 180_000,
};

const local = ['--store', 'local'];
const remote = ['--dataset', 'live'];
const triple = (name) => `<urn:${name}> <urn:p> <urn:o> .`;
const insert = (name) => `INSERT DATA { ${triple(name)} }`;
const select =
  'SELECT ?s ?p ?o ?g WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } } ORDER BY ?s';
const iri = (value) => ({ type: 'uri', value: 'urn:' + value });

// The model stores subject names. A fixed named graph makes a lost graph name
// observable even if a dump or restore preserves the number of triples.
async function check(cli, target, names) {
  const { results } = await cli.json(['query', ...target, select]);
  const expected = [...names].sort().map((name) => ({
    s: iri(name),
    p: iri('p'),
    o: iri('o'),
    ...(name === 'named' ? { g: iri('graph') } : {}),
  }));
  assert.deepEqual(results.bindings, expected, target.join(' '));
}

async function setup(cli, n) {
  const localRows = new Set(['named', 'local' + n]);
  const remoteRows = new Set(['remote' + n]);
  const created = await cli.json(['dataset', 'create', 'live']);
  assert.equal(created.name, 'live');
  assert.equal(typeof created.id, 'string');
  await cli.run(['update', ...remote, insert('remote' + n)]);
  await writeFile(
    join(cli.cwd, 'seed.nq'),
    triple('local' + n) + '\n<urn:named> <urn:p> <urn:o> <urn:graph> .\n',
  );
  await cli.run(['load', '--create', ...local, 'seed.nq']);
  async function checkBoth() {
    await check(cli, local, localRows);
    await check(cli, remote, remoteRows);
  }
  await checkBoth();
  return { localRows, remoteRows, checkBoth, id: created.id };
}

async function catalog(cli, model, n) {
  const copy = 'copy' + n;
  const renamed = 'renamed' + n;
  const list = async () => {
    const { datasets } = await cli.json(['dataset', 'list']);
    return datasets.map(({ name }) => name).sort();
  };
  await cli.run(['dataset', 'create', copy, '--data-dir', 'offline', '--server', cli.url], 2);
  assert.deepEqual(await list(), ['live']);
  assert.equal(existsSync(join(cli.cwd, 'offline')), false);
  await model.checkBoth();
  const clone = await cli.json(['dataset', 'clone', ...remote, '--to', copy]);
  assert.equal(clone.name, copy);
  assert.equal(typeof clone.id, 'string');
  assert.notEqual(clone.id, model.id);
  await check(cli, ['--dataset', copy], model.remoteRows);
  const { stderr } = await cli.run(['dataset', 'create', copy], 1);
  assert.match(stderr, /already exists/);
  assert.deepEqual(await list(), [copy, 'live']);
  await check(cli, ['--dataset', copy], model.remoteRows);
  await model.checkBoth();
  const moved = await cli.json(['dataset', 'rename', copy, renamed]);
  assert.equal(moved.id, clone.id);
  assert.deepEqual(await list(), ['live', renamed]);
  await check(cli, ['--dataset', renamed], model.remoteRows);
  await cli.json(['dataset', 'delete', '--yes', renamed]);
  assert.deepEqual(await list(), ['live']);
}

async function step(cli, model, { op, n, served }) {
  const { localRows, remoteRows } = model;
  const target = served ? remote : local;
  const names = served ? remoteRows : localRows;
  switch (op) {
    case 'write': {
      const name = 'item' + n;
      const verb = names.has(name) ? 'DELETE' : 'INSERT';
      await cli.run(['update', ...target, `${verb} DATA { ${triple(name)} }`]);
      if (verb === 'DELETE') names.delete(name);
      else names.add(name);
      break;
    }
    case 'concurrent': {
      // Reap both children even if one command fails.
      const results = await Promise.allSettled([
        cli.run(['update', ...local, insert('left' + n)]),
        cli.run(['update', ...remote, insert('right' + n)]),
      ]);
      for (const result of results) if (result.status === 'rejected') throw result.reason;
      localRows.add('left' + n);
      remoteRows.add('right' + n);
      break;
    }
    case 'conflict': {
      const args = served
        ? ['--server', cli.url, ...remote, ...local]
        : [...local, '--server', cli.url, ...remote];
      const { stdout, stderr } = await cli.run(['update', ...args, insert('forbidden' + n)], 2);
      assert.equal(stdout, '');
      assert.match(stderr, /--store/);
      assert.match(stderr, /--server/);
      break;
    }
    case 'invalid':
      await cli.run(['update', ...target, `INSERT DATA { ${triple('invalid' + n)}`], 1);
      break;
    case 'catalog':
      await catalog(cli, model, n);
      break;
    case 'branch': {
      const dev = 'dev' + n;
      const branch = [...local, '--branch', dev];
      const { stderr } = await cli.run(
        ['branch', 'create', ...local, '--server', cli.url, ...remote, dev],
        2,
      );
      assert.match(stderr, /--store/);
      assert.match(stderr, /--server/);
      for (const destination of [local, remote]) {
        const branches = await cli.json(['branch', 'list', ...destination]);
        assert.deepEqual(
          branches.map(({ name }) => name),
          ['main'],
        );
      }
      await model.checkBoth();
      await cli.run(['branch', 'create', ...local, dev]);
      await cli.run(['update', ...branch, insert(dev)]);
      await check(cli, branch, new Set([...localRows, dev]));
      await check(cli, local, localRows);
      await cli.run(['branch', 'merge', ...local, dev]);
      localRows.add(dev);
      break;
    }
    case 'compact':
      await cli.run(['dataset', 'compact', ...local]);
      break;
    case 'reload': {
      const { stdout } = await cli.run(['dump', ...target]);
      await writeFile(join(cli.cwd, 'dump.nq'), stdout);
      const copy = ['--store', 'reload'];
      await cli.run(['load', '--create', ...copy, 'dump.nq']);
      await check(cli, copy, names);
      break;
    }
    case 'human': {
      const query = ['query', ...target, 'SELECT ?s WHERE { ?s ?p ?o } ORDER BY ?s'];
      const { results } = await cli.json(query);
      const { stdout } = await cli.run([...query, '--format', 'text']);
      assert.deepEqual(
        stdout.match(/urn:\w+/g),
        results.bindings.map(({ s }) => s.value),
      );
      break;
    }
    default:
      assert.fail(op);
  }
}

const number = gen.int({ min: 0, max: 9 });
const action = (op) =>
  gen.record({ op: gen.constant(op), n: number, served: gen.bool(), order: number });
// Shuffle the transitions and interleave up to four independent writes. Shrinking
// can drop writes and simplify the order, destination and RDF values.
const transitions = [
  'concurrent',
  'conflict',
  'invalid',
  'catalog',
  'branch',
  'compact',
  'reload',
  'human',
];
const sequence = gen
  .tuple(...transitions.map(action), gen.array(action('write'), { maxLength: 4 }))
  .map((steps) => steps.flat().sort((a, b) => a.order - b.order));

cliTest(
  'fresh CLI processes preserve RDF and select exactly one destination',
  options,
  property(number, sequence, async (initial, steps, cx) => {
    await withCli(binary, async (cli) => {
      const model = await setup(cli, initial);
      for (const action of steps) {
        await step(cli, model, action);
        await model.checkBoth();
        cx.collect(action.op);
        if (['human', 'invalid', 'reload', 'write'].includes(action.op))
          cx.collect((action.served ? 'remote ' : 'local ') + action.op);
      }
    });
  })
    .cover('concurrent', 0)
    .cover('conflict', 0)
    .cover('reload', 0)
    .cover('compact', 0),
);

cliTest(
  'filesystem backups restore the captured RDF and refuse to overwrite a changed destination',
  { ...options, maxRuns: 2 },
  property(number, gen.array(number, { maxLength: 3 }), async (initial, changes, cx) => {
    await withCli(binary, async (cli) => {
      const model = await setup(cli, initial);
      await cli.run(['backup', 'repo', 'add', 'disk', '--path', join(cli.cwd, 'backups')]);
      for (const n of changes) await step(cli, model, { op: 'write', n, served: false });
      const snapshot = new Set(model.localRows);
      const backup = await cli.json([
        'backup',
        'create',
        ...local,
        '--repo',
        'disk',
        '--name',
        'first',
      ]);
      assert.equal(backup.commit.quads, snapshot.size);
      await cli.run(['update', ...local, insert('later')]);
      model.localRows.add('later');
      const restore = ['backup', 'restore', '--yes', '--repo', 'disk', 'first', '--to', 'restored'];
      const restored = ['--store', 'restored'];
      await cli.run(restore);
      await check(cli, restored, snapshot);
      cx.collect('restore');
      await cli.run(['update', ...restored, insert('keep')]);
      const { stderr } = await cli.run(restore, 1);
      assert.match(stderr, /--replace/);
      await check(cli, restored, new Set([...snapshot, 'keep']));
      await model.checkBoth();
      cx.collect('existing destination');
    });
  })
    .cover('restore', 0)
    .cover('existing destination', 0),
);
