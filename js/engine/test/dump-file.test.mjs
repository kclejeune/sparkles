import assert from 'node:assert/strict';
import {
  chmod,
  chown,
  link,
  lstat,
  mkdtemp,
  readFile,
  readdir,
  rm,
  stat,
  symlink,
  writeFile,
} from 'node:fs/promises';
import { constants, tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { gunzipSync } from 'node:zlib';
import {
  BudgetExceededError,
  CancelledError,
  Dataset,
  factory,
  InvalidInputError,
  QueryTimeoutError,
  StorageError,
  UnsupportedError,
} from '../dist/index.js';
import { native } from '../dist/native.js';

async function fixture(t) {
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-dump-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const ds = Dataset.memory();
  t.after(() => ds.close());
  await ds.load('<urn:a> <urn:p> <urn:o> .\n<urn:b> <urn:p> <urn:o> <urn:g> .\n', { format: 'nq' });
  const path = join(dir, 'out.nq.gz');
  await writeFile(path, 'old');
  return { dir, ds, path };
}

test('dumpToFile validates options before touching the destination', async (t) => {
  const { dir, ds, path } = await fixture(t);
  for (const options of [
    { format: 'invalid' },
    { compression: 'invalid' },
    { format: 'nq', compression: 'invalid' },
    { fromGraph: { termType: 'NamedNode', value: 'not an IRI' } },
    { fromGraph: factory.literal('urn:g') },
  ]) {
    await assert.rejects(ds.dumpToFile(path, options), InvalidInputError);
    assert.equal(await readFile(path, 'utf8'), 'old');
    await assert.rejects(ds.dumpToFile(join(dir, 'missing', 'out.nq'), options), InvalidInputError);
  }
  await assert.rejects(ds.dumpToFile(path, { format: 'ofn' }), UnsupportedError);
  await assert.rejects(ds.dumpToFile(join(dir, 'no-extension')), InvalidInputError);
  assert.equal(await readFile(path, 'utf8'), 'old');
  assert.deepEqual(await readdir(dir), ['out.nq.gz']);
});

test('dumpToFile infers compression independently and honors explicit overrides', async (t) => {
  const { dir, ds, path } = await fixture(t);
  const options = { format: 'nt', fromGraph: factory.namedNode('urn:g') };
  assert.equal(await ds.dumpToFile(path, options), 1n);
  const graph = gunzipSync(await readFile(path)).toString();
  assert.equal(graph.trim(), '<urn:b> <urn:p> <urn:o> .');
  assert.equal(await ds.dumpToFile(path, { ...options, compression: 'none' }), 1n);
  assert.equal(await readFile(path, 'utf8'), graph);
  assert.equal(await ds.dumpToFile(path, { compression: 'none' }), 2n);
  assert.match(await readFile(path, 'utf8'), /<urn:g>/);
  const other = join(dir, 'other.nq');
  assert.equal(await ds.dumpToFile(other, { compression: 'gzip' }), 2n);
  assert.deepEqual(gunzipSync(await readFile(other)), await readFile(path));
  assert.deepEqual((await readdir(dir)).sort(), ['other.nq', 'out.nq.gz']);
});

for (const before of [true, false]) {
  const title = before
    ? 'abort before the native dump preserves old bytes'
    : 'abort after publication returns the dump count';
  test(title, async (t) => {
    const { dir, ds, path } = await fixture(t);
    const handle = ds.handle;
    const original = handle.dumpFile;
    t.after(() => {
      handle.dumpFile = original;
    });
    const controller = new AbortController();
    handle.dumpFile = async function (...args) {
      if (before) controller.abort();
      const result = await original.apply(this, args);
      if (!before) controller.abort();
      return result;
    };
    const output = ds.dumpToFile(path, { signal: controller.signal });
    if (before) {
      await assert.rejects(output, (error) => error === controller.signal.reason);
      assert.equal(await readFile(path, 'utf8'), 'old');
    } else {
      assert.equal(await output, 2n);
      assert.match(gunzipSync(await readFile(path)).toString(), /<urn:g>/);
    }
    assert.deepEqual(await readdir(dir), ['out.nq.gz']);
  });
}

test(
  'a path dump follows an existing symlink and retains file permissions',
  { skip: process.platform === 'win32' },
  async (t) => {
    const { dir, ds, path } = await fixture(t);
    const link = join(dir, 'alias.nt');
    await symlink(path, link);
    await chmod(path, 0o640);
    assert.equal(await ds.dumpToFile(link, { fromGraph: factory.defaultGraph() }), 1n);
    assert.ok((await lstat(link)).isSymbolicLink());
    assert.equal((await stat(path)).mode & 0o777, 0o640);
    assert.equal((await readFile(path, 'utf8')).trim(), '<urn:a> <urn:p> <urn:o> .');
  },
);

for (const inherited of [true, false]) {
  const kind = inherited ? 'inherited' : 'non-enumerable';
  function controls(key, value) {
    const holder = Object.defineProperty({}, key, { get: () => value, enumerable: inherited });
    return inherited ? Object.create(holder) : holder;
  }

  test(`dumpToFile observes the ${kind} signal before starting`, async (t) => {
    const { ds, path } = await fixture(t);
    // Even a storage error used as the abort reason must retain its identity.
    const reason = new StorageError('stop');
    await assert.rejects(
      ds.dumpToFile(path, controls('signal', AbortSignal.abort(reason))),
      (error) => error === reason,
    );
    assert.equal(await readFile(path, 'utf8'), 'old');
  });

  test(`dumpToFile observes the ${kind} timeout before native work`, async (t) => {
    const { ds, path } = await fixture(t);
    const handle = ds.handle;
    const original = handle.dumpFile;
    t.after(() => {
      handle.dumpFile = original;
    });
    handle.dumpFile = async function (...args) {
      // The operation's timer is registered before this timer of equal delay.
      await new Promise((resolve) => setTimeout(resolve, 1));
      return original.apply(this, args);
    };
    await assert.rejects(ds.dumpToFile(path, controls('timeout', 1)), QueryTimeoutError);
    assert.equal(await readFile(path, 'utf8'), 'old');
  });
}

test('dumpToFile reports the OS error and the requested path for a missing parent', async (t) => {
  const { ds, dir } = await fixture(t);
  const path = join(dir, 'missing', 'out.nq');
  await assert.rejects(ds.dumpToFile(path), (error) => {
    assert.ok(error instanceof StorageError);
    assert.equal(error.details.code, 'ENOENT');
    assert.equal(typeof error.details.errno, 'number');
    if (process.platform !== 'win32') assert.equal(error.details.errno, constants.errno.ENOENT);
    assert.equal(error.details.path, path);
    assert.ok(error.message.includes(path));
    assert.doesNotMatch(error.message, /\.sparkles-out-/);
    return true;
  });
  assert.deepEqual(await readdir(dir), ['out.nq.gz']);
});

test(
  'a replacement keeps the original Unix user, group and access bits',
  { skip: !process.getgroups },
  async (t) => {
    const { ds, path } = await fixture(t);
    const { uid, gid } = await stat(path);
    const other = process.getgroups().find((group) => group !== gid);
    if (other === undefined) return t.skip('requires a second group');
    try {
      await chown(path, uid, other);
    } catch (e) {
      if (['EPERM', 'EINVAL', 'ENOTSUP'].includes(e.code))
        return t.skip('cannot set a second group');
      throw e;
    }
    await chmod(path, 0o640);
    assert.equal((await stat(path)).gid, other);
    assert.equal(await ds.dumpToFile(path), 2n);
    const replaced = await stat(path);
    assert.equal(replaced.uid, uid);
    assert.equal(replaced.gid, other);
    assert.equal(replaced.mode & 0o777, 0o640);
    assert.match(gunzipSync(await readFile(path)).toString(), /<urn:g>/);
  },
);

test(
  'dumpToFile leaves hard-link aliases intact and refuses dangling symlinks',
  { skip: process.platform === 'win32' },
  async (t) => {
    const { ds, path, dir } = await fixture(t);
    const alias = join(dir, 'alias.nq');
    await link(path, alias);
    assert.equal(await ds.dumpToFile(path), 2n);
    assert.equal(await readFile(alias, 'utf8'), 'old');
    const dangling = join(dir, 'dangling.nq');
    await symlink('missing', dangling);
    await assert.rejects(ds.dumpToFile(dangling), StorageError);
    assert.ok((await lstat(dangling)).isSymbolicLink());
    assert.deepEqual((await readdir(dir)).sort(), ['alias.nq', 'dangling.nq', 'out.nq.gz']);
  },
);

test('dumpToFile propagates an abort reason without inspecting its prototype', async (t) => {
  const { ds, path } = await fixture(t);
  const reason = new Proxy(
    {},
    {
      getPrototypeOf() {
        throw new Error('unexpected inspection');
      },
    },
  );
  const signal = AbortSignal.abort(reason);
  let caught;
  try {
    await ds.dumpToFile(path, { signal });
  } catch (error) {
    caught = error;
  }
  assert.equal(caught, reason);
  assert.equal(await readFile(path, 'utf8'), 'old');
});

test('dumpToString bounds encoded bytes and cancels on overflow', async (t) => {
  const { ds } = await fixture(t);
  await ds.load('<urn:s> <urn:p> "héllo" .', { format: 'nt' });
  const text = await ds.dumpToString();
  const size = Buffer.byteLength(text);
  assert.ok(size > text.length);
  assert.equal(await ds.dumpToString({ maxBytes: size }), text);
  await assert.rejects(ds.dumpToString({ maxBytes: size - 1 }), BudgetExceededError);
  await assert.rejects(ds.dumpToString({ maxBytes: -1 }), InvalidInputError);
  assert.equal(
    await ds.dumpToString({ fromGraph: factory.namedNode('urn:empty'), maxBytes: 0 }),
    '',
  );
});

test('a dump interrupted between pulls reports the emitted prefix', async (t) => {
  const { ds } = await fixture(t);
  const controller = new AbortController();
  const reader = ds.dump({ signal: controller.signal }).getReader();
  const first = await reader.read();
  assert.ok(first.value.byteLength > 0);
  const reason = new Error('stop');
  controller.abort(reason);
  await assert.rejects(reader.read(), (error) => {
    assert.ok(error instanceof CancelledError);
    assert.match(error.message, /partial output/);
    assert.equal(error.details.bytesWritten, first.value.byteLength);
    assert.equal(error.cause, reason);
    return true;
  });
});

test('triple dumps require scope before any bytes are published and binary dumps require a byte sink', async (t) => {
  const { dir, ds, path } = await fixture(t);
  for (const format of ['nt', 'ttl', 'rdf/json']) {
    await assert.rejects(ds.dumpToString({ format }), InvalidInputError);
    await assert.rejects(ds.dumpToFile(path, { format }), InvalidInputError);
    assert.equal(await readFile(path, 'utf8'), 'old');
  }
  await assert.rejects(ds.dumpToFile(join(dir, 'new.ttl.gz')), InvalidInputError);
  assert.deepEqual(await readdir(dir), ['out.nq.gz']);
  for (const options of [
    { format: 'thrift' },
    { format: 'rpb' },
    { format: 'application/rdf+protobuf' },
    { compression: 'gzip' },
  ]) {
    await assert.rejects(ds.dumpToString(options), InvalidInputError);
    assert.ok((await new Response(ds.dump(options)).arrayBuffer()).byteLength > 0);
  }
  assert.equal(
    (await ds.dumpToString({ format: 'nt', fromGraph: factory.defaultGraph() })).trim(),
    '<urn:a> <urn:p> <urn:o> .',
  );
  assert.equal(
    (await ds.dumpToString({ format: 'nt', fromGraph: factory.namedNode('urn:g') })).trim(),
    '<urn:b> <urn:p> <urn:o> .',
  );
});

test('dumpToFile keeps the old file when the dump passes maxBytes', async (t) => {
  const { dir, ds, path } = await fixture(t);
  const size = Buffer.byteLength(await ds.dumpToString());
  for (const maxBytes of [0, size - 1])
    await assert.rejects(ds.dumpToFile(path, { compression: 'none', maxBytes }), (error) => {
      assert.ok(error instanceof BudgetExceededError);
      assert.equal(error.details.budget, 'result-bytes');
      assert.equal(error.details.limit, String(maxBytes));
      return true;
    });
  await assert.rejects(ds.dumpToFile(path, { maxBytes: 1 }), BudgetExceededError);
  await assert.rejects(ds.dumpToFile(path, { maxBytes: 1.5 }), InvalidInputError);
  assert.equal(await readFile(path, 'utf8'), 'old');
  assert.deepEqual(await readdir(dir), ['out.nq.gz']);
  assert.equal(await ds.dumpToFile(path, { compression: 'none', maxBytes: size }), 2n);
});

test('byte streams obey maxBytes, chunkBytes and timeout, and hand over their memory', async (t) => {
  const { ds } = await fixture(t);
  const long = 'x'.repeat(1000);
  await ds.addAll(
    Array.from({ length: 700 }, (_, i) =>
      factory.quad(
        factory.namedNode(`urn:s${i}`),
        factory.namedNode('urn:p'),
        factory.literal(long + i),
      ),
    ),
  );
  const read = async (stream) => {
    const chunks = [];
    for await (const chunk of stream) chunks.push(chunk);
    return chunks;
  };
  const query = 'SELECT ?s ?o WHERE { ?s <urn:p> ?o }';
  const streams = {
    dump: async (options) => ds.dump(options),
    query: (options) => ds.queryToStream(query, options),
  };
  for (const [name, open] of Object.entries(streams)) {
    const chunks = await read(await open({}));
    const whole = Buffer.concat(chunks);
    assert.ok(whole.length > 700_000);
    // the first bytes do not wait for a chunk of the full size
    assert.ok(chunks[0].length <= 64 << 10);
    assert.ok(Math.max(...chunks.map((c) => c.length)) <= (name === 'dump' ? 256 : 64) << 10);
    const small = await read(await open({ chunkBytes: 4096 }));
    assert.ok(small.every((c) => c.length <= 4096));
    assert.equal(Buffer.concat(small).length, whole.length);
    const [chunk] = small;
    structuredClone(chunk, { transfer: [chunk.buffer] });
    assert.equal(chunk.length, 0);

    assert.equal(
      Buffer.concat(await read(await open({ maxBytes: whole.length }))).length,
      whole.length,
    );
    let received = 0;
    await assert.rejects(
      async () => {
        for await (const c of await open({ maxBytes: whole.length - 1 })) received += c.length;
      },
      (error) => {
        assert.ok(error instanceof BudgetExceededError);
        assert.equal(error.details.maxBytes, whole.length - 1);
        assert.equal(error.details.bytesWritten, received);
        return true;
      },
    );
    assert.ok(received < whole.length);
    await assert.rejects(async () => read(await open({ timeout: 0 })), QueryTimeoutError);
    for (const options of [{ maxBytes: -1 }, { chunkBytes: 10 }, { chunkBytes: 5 << 20 }])
      await assert.rejects(async () => open(options), InvalidInputError);
  }
});

test('a dump with a timeout of zero is refused by the engine', async (t) => {
  const { ds, path } = await fixture(t);
  const { dumpFile, dumpStream } = ds.handle;
  t.after(() => Object.assign(ds.handle, { dumpFile, dumpStream }));
  const sent = [];
  ds.handle.dumpFile = function (file, options, cancel) {
    sent.push(JSON.parse(options).timeout);
    return dumpFile.call(this, file, options, cancel);
  };
  ds.handle.dumpStream = function (options, cancel) {
    sent.push(JSON.parse(options).timeout);
    return dumpStream.call(this, options, cancel);
  };
  await assert.rejects(ds.dump({ timeout: 0 }).getReader().read(), QueryTimeoutError);
  await assert.rejects(ds.dumpToFile(path, { timeout: 0 }), QueryTimeoutError);
  assert.equal(await readFile(path, 'utf8'), 'old');
  assert.ok(sent.length > 0 && sent.every((timeout) => timeout === 0));
  // The addon refuses it alone, with no timer of JavaScript's to race.
  const options = JSON.stringify({ format: 'nq', timeout: 0 });
  assert.throws(() => dumpStream.call(ds.handle, options, new native.Cancellation()), /time/i);
  await assert.rejects(dumpFile.call(ds.handle, path, options, new native.Cancellation()), /time/i);
  assert.equal(await readFile(path, 'utf8'), 'old');
});

test('queryToStream reads inherited and non-enumerable limits', async (t) => {
  const { ds } = await fixture(t);
  const { queryStream } = ds.handle;
  t.after(() => Object.assign(ds.handle, { queryStream }));
  let sent;
  ds.handle.queryStream = function (text, options, cancel) {
    sent = JSON.parse(options);
    return queryStream.call(this, text, options, cancel);
  };
  const query = 'SELECT ?s WHERE { ?s ?p ?o }';
  for (const inherited of [true, false]) {
    const hold = (values) => {
      const holder = {};
      for (const [key, value] of Object.entries(values))
        Object.defineProperty(holder, key, { get: () => value, enumerable: inherited });
      return inherited ? Object.create(holder) : holder;
    };
    const stream = await ds.queryToStream(query, hold({ maxBytes: 1, chunkBytes: 2048 }));
    assert.equal(sent.chunkBytes, 2048);
    assert.equal('maxBytes' in sent, false);
    await assert.rejects(new Response(stream).text(), BudgetExceededError);
    for (const wrong of [{ maxBytes: -1 }, { chunkBytes: 1 }])
      await assert.rejects(ds.queryToStream(query, hold(wrong)), InvalidInputError);
  }
});
