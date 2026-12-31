// Run with mise run node:test:client. Tear honors PBT_SEED, PBT_MAX_RUNS and
// PBT_REPLAY (select the failing property with the reported --test-name-pattern).
import { AsyncLocalStorage } from 'node:async_hooks';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { createNodePropTest } from '@anomaly/tear/pbt/node';
import { withCli } from './fixtures/cli.mjs';

const binary = process.env.SPARKLES_CLIENT_TEST_SERVER_BIN;
// Tear runs all trials and shrinks inside one node:test callback without passing its context.
const testSignal = new AsyncLocalStorage();
const wrapTest = (registrar) => (name, optionsOrFn, maybeFn) => {
  const fn = typeof optionsOrFn === 'function' ? optionsOrFn : maybeFn;
  const wrapped = (t) => testSignal.run(t.signal, () => fn(t));
  return typeof optionsOrFn === 'function'
    ? registrar(name, wrapped)
    : registrar(name, optionsOrFn, wrapped);
};
const signalTest = wrapTest(test);
signalTest.skip = wrapTest(test.skip);
signalTest.only = wrapTest(test.only);
signalTest.todo = test.todo;
const propTest = createNodePropTest(signalTest);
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

// Local --format text renders Jena's ASCII table (`tools::table::write_table`).
function parseLocalTable(stdout) {
  assert.match(stdout, /\n$/, 'local table output must end with a newline');
  const lines = stdout.slice(0, -1).split('\n');
  assert.ok(lines.length >= 4, `expected table frame, got:\n${stdout}`);
  const border = lines[0];
  assert.match(border, /^-+$/, `expected top table border, got ${JSON.stringify(border)}`);
  assert.equal(lines.at(-1), border, 'bottom table border must match top border');
  assert.equal(lines[2], '='.repeat(border.length), 'header separator must match table width');
  assert.equal(lines[1].length, border.length, 'header width must match table width');
  assert.match(lines[1], /^\| \?s\s* \|$/, `unexpected table header ${JSON.stringify(lines[1])}`);
  const values = [];
  for (const row of lines.slice(3, -1)) {
    assert.equal(row.length, border.length, `row width mismatch: ${JSON.stringify(row)}`);
    const match = /^\| <(urn:[^\s<>]+)>\s* \|$/.exec(row);
    assert.ok(match, `expected table IRI row, got ${JSON.stringify(row)}`);
    values.push(match[1]);
  }
  return values;
}

// Remote --format text negotiates SPARQL TSV (`Accept: text/tab-separated-values`).
function parseRemoteTsv(stdout) {
  assert.match(stdout, /\n$/, 'remote TSV output must end with a newline');
  const lines = stdout.slice(0, -1).split('\n');
  assert.equal(lines[0], '?s', `expected TSV header ?s, got ${JSON.stringify(lines[0])}`);
  const values = [];
  for (const row of lines.slice(1)) {
    const match = /^<(urn:[^\s<>]+)>$/.exec(row);
    assert.ok(match, `expected TSV IRI row, got ${JSON.stringify(row)}`);
    values.push(match[1]);
  }
  return values;
}

function parseStats(stdout) {
  const gen = /^generation\s+(\S+)$/m.exec(stdout);
  const base = /^\s+base\s+(\d+)$/m.exec(stdout);
  const delta = /^\s+delta \+\/-\s+(\d+)\s*\/\s*(\d+)$/m.exec(stdout);
  assert.ok(gen, `missing generation line in stats:\n${stdout}`);
  assert.ok(base, `missing base line in stats:\n${stdout}`);
  assert.ok(delta, `missing delta line in stats:\n${stdout}`);
  return {
    generation: gen[1],
    base: Number(base[1]),
    deltaInserts: Number(delta[1]),
    deltaDeletes: Number(delta[2]),
  };
}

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
  cli.signal?.throwIfAborted();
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
      const branchNames = async (destination) =>
        (await cli.json(['branch', 'list', ...destination])).map(({ name }) => name);
      const { stderr } = await cli.run(
        ['branch', 'create', ...local, '--server', cli.url, ...remote, dev],
        2,
      );
      assert.match(stderr, /--store/);
      assert.match(stderr, /--server/);
      assert.deepEqual(await branchNames(local), ['main']);
      const remoteBefore = await branchNames(remote);
      assert.deepEqual(remoteBefore, ['main']);
      await model.checkBoth();
      await cli.run(['branch', 'create', ...local, dev]);
      await cli.run(['update', ...branch, insert(dev)]);
      assert.deepEqual(await branchNames(remote), remoteBefore);
      await check(cli, branch, new Set([...localRows, dev]));
      await check(cli, local, localRows);
      await cli.run(['branch', 'merge', ...local, dev]);
      assert.deepEqual(await branchNames(remote), remoteBefore);
      localRows.add(dev);
      break;
    }
    case 'compact': {
      const currentPath = join(cli.cwd, 'local', 'CURRENT');
      const before = (await readFile(currentPath, 'utf8')).trim();
      assert.match(before, /^gen-\d+$/, `unexpected initial generation ${before}`);
      const { stderr } = await cli.run(['dataset', 'compact', ...local]);
      const after = (await readFile(currentPath, 'utf8')).trim();
      assert.match(after, /^gen-\d+$/, `unexpected compacted generation ${after}`);
      assert.ok(
        BigInt(after.slice(4)) > BigInt(before.slice(4)),
        'compaction must advance the local store generation',
      );
      assert.match(stderr, new RegExp(`compacted into ${after}\\b`));
      const stats = parseStats((await cli.run(['dataset', 'stats', ...local])).stdout);
      assert.equal(stats.generation, after);
      assert.equal(stats.base, localRows.size);
      assert.equal(stats.deltaInserts, 0);
      assert.equal(stats.deltaDeletes, 0);
      break;
    }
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
      const jsonValues = results.bindings.map(({ s }) => s.value);
      const expected = [...names]
        .filter((name) => name !== 'named')
        .sort()
        .map((name) => 'urn:' + name);
      const { stdout } = await cli.run([...query, '--format', 'text']);
      const humanValues = served ? parseRemoteTsv(stdout) : parseLocalTable(stdout);
      assert.deepEqual(jsonValues, expected, `${target.join(' ')} json`);
      assert.deepEqual(humanValues, jsonValues, `${target.join(' ')} human vs json`);
      assert.deepEqual(humanValues, expected, `${target.join(' ')} human vs model`);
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
    await withCli(
      binary,
      async (cli) => {
        const model = await setup(cli, initial);
        for (const action of steps) {
          await step(cli, model, action);
          await model.checkBoth();
          cx.collect(action.op);
          if (['human', 'invalid', 'reload', 'write'].includes(action.op))
            cx.collect((action.served ? 'remote ' : 'local ') + action.op);
        }
      },
      { signal: testSignal.getStore() },
    );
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
    await withCli(
      binary,
      async (cli) => {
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
        const restore = [
          'backup',
          'restore',
          '--yes',
          '--repo',
          'disk',
          'first',
          '--to',
          'restored',
        ];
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
      },
      { signal: testSignal.getStore() },
    );
  })
    .cover('restore', 0)
    .cover('existing destination', 0),
);

function assertPidExited(pid, label) {
  assert.throws(
    () => process.kill(pid, 0),
    (error) => error && error.code === 'ESRCH',
    `${label} process ${pid} should have been reaped`,
  );
}

test('human output parsers reject JSON payloads', () => {
  const jsonPayload = JSON.stringify({
    head: { vars: ['s'] },
    results: { bindings: [{ s: { type: 'uri', value: 'urn:a' } }] },
  });
  assert.throws(() => parseLocalTable(jsonPayload));
  assert.throws(() => parseLocalTable(jsonPayload + '\n'));
  assert.throws(() => parseRemoteTsv(jsonPayload));
  assert.throws(() => parseRemoteTsv(jsonPayload + '\n'));
  assert.deepEqual(
    parseLocalTable('-----------\n| ?s      |\n===========\n| <urn:a> |\n-----------\n'),
    ['urn:a'],
  );
  assert.deepEqual(parseRemoteTsv('?s\n<urn:a>\n'), ['urn:a']);
});

test(
  'withCli cancellation reaps active child processes and removes tempdirs',
  { timeout: 10_000 },
  async () => {
    const scratch = await mkdtemp(join(tmpdir(), 'sparkles-cli-cancel-'));
    try {
      const fakeBin = process.execPath;
      const serverPidFile = join(scratch, 'server.pid');
      const startupPidFile = join(scratch, 'startup.pid');
      const childPidFile = join(scratch, 'child.pid');
      const fakeCli = `
import { realpathSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
const [mode, pidFile] = process.argv.slice(1);
writeFileSync(pidFile, \`\${process.pid}\\n\${realpathSync.native(process.cwd())}\\n\`);
if (mode === 'serve') {
  const server = createServer((req, res) => {
    res.writeHead(200);
    res.end('ok');
  });
  server.listen(0, '127.0.0.1', () => {
    const { port } = server.address();
    process.stdout.write(
      \`2026-12-30T00:00:00.000Z  INFO sparkles: Sparkles 0.1.0 listening on http://127.0.0.1:\${port}/ (UI at /ui/), opening 0 datasets\\n\`,
    );
  });
  setInterval(() => {}, 60_000);
} else if (mode === 'hang-start' || mode === 'hang-child') {
  setInterval(() => {}, 60_000);
} else {
  process.exit(2);
}
`;
      const fakeArgs = (mode, file) => ['--input-type=module', '-e', fakeCli, mode, file];

      const readPidAndCwd = async (file) => {
        const [pidText, dir] = (await readFile(file, 'utf8')).trim().split('\n');
        return { pid: Number(pidText), dir };
      };

      // 1. Cancellation during an active CLI child reaps both the server and the CLI child.
      let activeCwd;
      let canonicalCwd;
      const childSignal = AbortSignal.timeout(1000);
      await assert.rejects(
        withCli(
          fakeBin,
          async (cli) => {
            activeCwd = cli.cwd;
            canonicalCwd = await realpath(cli.cwd);
            assert.equal(existsSync(activeCwd), true);
            await cli.run(fakeArgs('hang-child', childPidFile));
          },
          { signal: childSignal, serverArgs: fakeArgs('serve', serverPidFile) },
        ),
        (error) => error === childSignal.reason && error.name === 'TimeoutError',
      );
      const serverInfo = await readPidAndCwd(serverPidFile);
      const childInfo = await readPidAndCwd(childPidFile);
      assertPidExited(serverInfo.pid, 'server');
      assertPidExited(childInfo.pid, 'CLI child');
      assert.ok(activeCwd);
      assert.ok(canonicalCwd);
      assert.equal(serverInfo.dir, canonicalCwd);
      assert.equal(childInfo.dir, canonicalCwd);
      assert.equal(existsSync(activeCwd), false, 'trial tempdir should be removed on cancellation');

      // 2. Subsequent trial with the aborted signal fails immediately without spawning.
      let trialRan = false;
      await assert.rejects(
        withCli(
          fakeBin,
          async () => {
            trialRan = true;
          },
          { signal: childSignal, serverArgs: fakeArgs('hang-start', startupPidFile) },
        ),
        (error) => error === childSignal.reason && error.name === 'TimeoutError',
      );
      assert.equal(trialRan, false);
      assert.equal(
        existsSync(startupPidFile),
        false,
        'aborted signal must not start another server',
      );

      // 3. Cancellation during server startup reaps the server process and removes the tempdir.
      const startSignal = AbortSignal.timeout(1000);
      await assert.rejects(
        withCli(
          fakeBin,
          async () => {
            assert.fail('trial must not start after startup abort');
          },
          { signal: startSignal, serverArgs: fakeArgs('hang-start', startupPidFile) },
        ),
        (error) => error === startSignal.reason && error.name === 'TimeoutError',
      );
      const startupInfo = await readPidAndCwd(startupPidFile);
      assertPidExited(startupInfo.pid, 'starting server');
      assert.ok(startupInfo.dir);
      assert.equal(
        existsSync(startupInfo.dir),
        false,
        'startup tempdir should be removed on cancellation',
      );
    } finally {
      await rm(scratch, { recursive: true, force: true });
    }
  },
);
