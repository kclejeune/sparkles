// A model of datasets, transactions, cursors, catalogs and backups for the stateful tests of
// the engine. Every handle is checked against plain JavaScript sets, so the same sequences
// run over the stand-in addon and over the native one.

import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { gen, property } from '@anomaly/tear/pbt';

const NAMES = ['a', 'b', 'c'];
const QUADS = 8;
const SELECT = 'SELECT * { ?s ?p ?o }';
const XSD_INTEGER = 'http://www.w3.org/2001/XMLSchema#integer';
const data = (verb, n) => `${verb} DATA { <urn:s${n % 2}> <urn:p> ${n} }`;
const turn = () => new Promise((resolve) => setImmediate(resolve));
const steps = async (n) => {
  for (let i = 0; i < n; i++) await null;
};
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;
/** Fail instead of hanging when a promise never settles. */
async function settled(promise, what) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(
      () => reject(new assert.AssertionError({ message: `${what} hangs` })),
      20_000,
    );
  });
  try {
    return await Promise.race([promise, late]);
  } finally {
    clearTimeout(timer);
  }
}

const number = gen.int({ min: 0, max: QUADS - 1 });
const numbers = gen.array(number, { maxLength: 5 });
const index = gen.int({ min: 0, max: 20 });
const step = gen.record({
  op: gen.frequency([
    [6, gen.constantFrom('add', 'delete', 'has', 'match', 'query', 'count')],
    [4, gen.constantFrom('addAll', 'replace', 'update', 'hasAll', 'failingAddAll')],
    [4, gen.constantFrom('begin', 'burst', 'burst', 'burst')],
    [4, gen.constantFrom('open', 'next', 'next', 'next', 'return')],
    [3, gen.constantFrom('create', 'get', 'rename', 'remove', 'list')],
    [3, gen.constantFrom('clone', 'cloneToMemory', 'backup', 'restore', 'backups', 'unback')],
    [2, gen.constantFrom('close', 'useClosed')],
  ]),
  on: index,
  n: number,
  ns: numbers,
  name: gen.constantFrom(...NAMES),
  to: gen.constantFrom(...NAMES),
  size: gen.int({ min: 1, max: 3 }),
  end: gen.constantFrom(null, null, 'commit', 'rollback', 'abort'),
  burst: gen.array(
    gen.record({
      op: gen.constantFrom(
        ...['add', 'delete', 'addAll', 'deleteAll', 'removeMatching', 'update', 'match', 'query'],
      ),
      n: number,
      ns: numbers,
    }),
    { maxLength: 5 },
  ),
});
// most sequences are long, and a failing one still shrinks to a short one
const sequences = (longest) =>
  gen.frequency([
    [1, gen.array(step, { maxLength: 10 })],
    [3, gen.array(step, { minLength: Math.floor(longest / 2), maxLength: longest })],
  ]);
const race = gen.record({
  calls: gen.array(
    gen.record({
      op: gen.constantFrom(
        ...['add', 'addAll', 'update', 'query', 'match', 'unread', 'begin', 'prepare', 'txQuery'],
        ...['txMatch', 'txUnread', 'txAdd', 'txCommit', 'hasAll', 'cloneToMemory', 'dump'],
      ),
      after: gen.int({ min: 0, max: 12 }),
    }),
    { minLength: 1, maxLength: 6 },
  ),
  end: gen.constantFrom('dataset', 'catalog', 'commit', 'rollback', 'abort'),
  after: gen.int({ min: 0, max: 40 }),
});

/**
 * The property that every sequence of calls agrees with the model and leaves nothing open.
 * `backend` gives `engine`, `openCatalog()`, `openRepository()`, `kind` and `leaks()`.
 */
export function agreesWithModel(backend) {
  const { Dataset, SparklesError, InvalidInputError, BusyError, factory } = backend.engine;
  const quad = (n) =>
    factory.quad(
      factory.namedNode(`urn:s${n % 2}`),
      factory.namedNode('urn:p'),
      factory.literal(`${n}`, factory.namedNode(XSD_INTEGER)),
    );
  const quads = (ns) => ns.map(quad);
  const value = (row) => Number((row.object ?? row.get('o')).value);
  const sorted = (set) => [...set].sort((a, b) => a - b);
  const read = async (rows) => sorted((await rows.toArray()).map(value));

  class Trial {
    // `live` holds the open handles, each with the stored set that it reads and writes
    live = [];
    dead = [];
    catalogued = new Map();
    saved = new Map();
    cursors = [];
    events = new Set();
    seen(event) {
      this.events.add(event);
    }
    pick(list, at) {
      return list[at % list.length];
    }
    adopt(ds, store) {
      const handle = { ds, store };
      this.live.push(handle);
      return handle;
    }
    fails(promise, kind = SparklesError) {
      return assert.rejects(promise, (error) => {
        assert.ok(error instanceof kind, `${error?.name}: ${error?.message}`);
        assert.notEqual(error.name, 'InternalError', error.message);
        return true;
      });
    }
    async step(s) {
      const handle = this.pick(this.live, s.on);
      const { ds, store } = handle;
      const { op, n, ns, name, to } = s;
      const busy = store.tx !== undefined;
      const state = store.quads;
      const noWait = { noWait: true };
      // each of these changes the store in a commit of its own
      const write = async (call, next, expected) => {
        if (busy) return this.fails(call(noWait), BusyError);
        const result = await call(noWait);
        store.quads = next;
        if (expected) assert.deepEqual(expected(result), expected.want);
      };
      switch (op) {
        case 'add':
          if (busy) return;
          assert.equal(await ds.add(quad(n)), !state.has(n));
          store.quads = new Set(state).add(n);
          return;
        case 'delete':
          if (busy) return;
          assert.equal(await ds.delete(quad(n)), state.has(n));
          store.quads = new Set([...state].filter((m) => m !== n));
          return;
        case 'has':
          return assert.equal(await ds.has(quad(n)), state.has(n));
        case 'hasAll':
          return assert.deepEqual(
            await ds.hasAll(quads(ns)),
            ns.map((m) => state.has(m)),
          );
        case 'match':
          return assert.deepEqual(await read(ds.match()), sorted(state));
        case 'query':
          return assert.deepEqual(await read(await ds.query(SELECT)), sorted(state));
        case 'count':
          return assert.equal(await ds.count(), BigInt(state.size));
        case 'addAll': {
          const next = new Set([...state, ...ns]);
          return write(
            async (o) =>
              assert.equal(
                (await ds.addAll(quads(ns), o)).inserted,
                BigInt(next.size - state.size),
              ),
            next,
          );
        }
        case 'replace':
          return write((o) => ds.replace(quads(ns), o), new Set(ns));
        case 'update':
          return write((o) => ds.update(data('INSERT', n), o), new Set(state).add(n));
        case 'failingAddAll': {
          // the input fails after some of it was read, so none of it may stay
          const input = (async function* () {
            yield* quads(ns);
            throw new InvalidInputError('input failed');
          })();
          return this.fails(ds.addAll(input, noWait));
        }
        case 'begin':
          if (busy) return this.fails(ds.beginTransaction(noWait), BusyError);
          return this.begin(handle);
        case 'burst':
          if (!busy) await this.begin(handle);
          return this.burst(store, s);
        case 'open': {
          // on the open transaction or on the dataset
          const of = busy && n % 2 ? store.tx : { quads: state };
          const from = of.tx ?? ds;
          const rows = n % 4 < 2 ? from.match() : await from.query(SELECT, { batchSize: s.size });
          const rest = new Set(of.quads);
          this.cursors.push({ it: rows[Symbol.asyncIterator](), rest, handle, tx: of.tx });
          return;
        }
        case 'next':
        case 'return': {
          if (!this.cursors.length) return this.step({ ...s, op: 'open' });
          const cursor = this.pick(this.cursors, s.on);
          const over = cursor.tx ? cursor.tx.isEnded : !this.live.includes(cursor.handle);
          const ended = cursor.returned || over;
          // a match that had not answered when its owner ended reports that instead
          const late = (error) => {
            if (!ended || !(error instanceof InvalidInputError)) throw error;
            return { done: true };
          };
          if (op === 'return') {
            cursor.returned = true;
            return assert.equal((await cursor.it.return().catch(late)).done, true);
          }
          const { done, value: row } = await cursor.it.next().catch(late);
          this.seen(ended ? 'cursor of an ended owner' : 'row of a cursor');
          if (ended) return assert.equal(done, true, 'a closed cursor gave a row');
          if (done) return assert.deepEqual(sorted(cursor.rest), [], 'a cursor ended early');
          return assert.ok(cursor.rest.delete(value(row)), 'a cursor gave a wrong row');
        }
        case 'create':
        case 'get': {
          const known = this.catalogued.get(name);
          if (op === 'create' && known)
            return this.fails(this.catalog.create(name, { kind: backend.kind }));
          const found = await (op === 'create'
            ? this.catalog.create(name, { kind: backend.kind })
            : this.catalog.get(name));
          if (op === 'get' && !known) return assert.equal(found, null);
          const kept = known ?? { quads: new Set() };
          this.catalogued.set(name, kept);
          this.adopt(found, kept);
          return;
        }
        case 'rename':
        case 'clone': {
          const source = this.catalogued.get(name);
          // copying waits for the writer
          if (source?.tx) return;
          if (!source || this.catalogued.has(to)) return this.fails(this.catalog[op](name, to));
          // a stored dataset is renamed only while nothing else has it open
          if (op === 'rename') await this.closeAll(source);
          const made = await this.catalog[op](name, to);
          const copy = op === 'rename' ? source : { quads: new Set(source.quads) };
          if (op === 'rename') this.catalogued.delete(name);
          this.catalogued.set(to, copy);
          this.adopt(made, copy);
          return;
        }
        case 'remove': {
          const source = this.catalogued.get(name);
          if (source?.tx) return;
          await this.closeAll(source);
          assert.equal(await this.catalog.delete(name), source !== undefined);
          this.catalogued.delete(name);
          return;
        }
        case 'list':
          return assert.deepEqual(
            (await this.catalog.list()).map((info) => info.name.replace(/^\//, '')).sort(),
            [...this.catalogued.keys()].sort(),
          );
        case 'cloneToMemory':
          if (busy) return;
          this.adopt(await ds.cloneToMemory('copy'), { quads: new Set(state) });
          return;
        case 'backup': {
          if (busy) return;
          const create = ds.backups(this.repository).create(name);
          if (this.saved.has(name)) return this.fails(create);
          await create;
          this.saved.set(name, new Set(state));
          return;
        }
        case 'restore': {
          if (n % 4 && !this.saved.has(name)) await this.step({ ...s, op: 'backup' });
          const kept = this.saved.get(name);
          const restore = this.catalog.restore(this.repository, name, to);
          if (!kept || this.catalogued.has(to)) return this.fails(restore);
          const restored = { quads: new Set(kept) };
          this.adopt(await restore, restored);
          this.seen('restore');
          this.catalogued.set(to, restored);
          return;
        }
        case 'backups':
          return assert.deepEqual(
            (await this.repository.list()).map((backup) => backup.name).sort(),
            [...this.saved.keys()].sort(),
          );
        case 'unback':
          if (busy || !this.saved.has(name)) return;
          await ds.backups(this.repository).delete(name);
          this.saved.delete(name);
          return;
        case 'close':
          return this.close(handle);
        case 'useClosed':
          if (!this.dead.length) await this.close(handle);
          await this.useClosed(this.pick(this.dead, s.on));
      }
    }
    async begin(owner) {
      const controller = new AbortController();
      const tx = await owner.ds.beginTransaction({ signal: controller.signal, timeout: 60_000 });
      owner.store.tx = { tx, controller, owner, quads: new Set(owner.store.quads) };
    }
    /** Close a handle twice at once; its transaction ends with it. */
    async close(handle) {
      const { tx } = handle.store;
      this.seen('close');
      this.live.splice(this.live.indexOf(handle), 1);
      this.dead.push(handle);
      if (!this.live.length) this.adopt(Dataset.memory(), { quads: new Set() });
      await Promise.all([handle.ds.close(), handle.ds.close()]);
      if (tx?.owner !== handle) return;
      handle.store.tx = undefined;
      tx.tx.isEnded = true;
      await this.useEnded(tx.tx);
    }
    async closeAll(store) {
      for (const handle of this.live.filter((h) => h.store === store)) await this.close(handle);
    }
    async useClosed({ ds }) {
      await ds.close();
      const calls = [
        () => ds.count(),
        () => ds.add(quad(0)),
        () => ds.addAll([quad(0)]),
        () => ds.has(quad(0)),
        () => ds.hasAll([quad(0)]),
        () => ds.query(SELECT),
        () => ds.prepare(SELECT),
        () => ds.update(data('INSERT', 0)),
        () => ds.beginTransaction(),
        () => ds.cloneToMemory('copy'),
        () => ds.backups(this.repository).create('late'),
        async () => ds.match().toArray(),
        async () => ds.dumpToString({ format: 'nq' }),
      ];
      for (const call of calls) await this.fails((async () => call())(), InvalidInputError);
    }
    async useEnded(tx) {
      await tx.rollback();
      // no one reads this match, whose failure must stay quiet
      tx.match();
      for (const call of [
        () => tx.add(quad(0)),
        () => tx.delete(quad(0)),
        () => tx.addAll([quad(0)]),
        () => tx.removeMatching(),
        () => tx.query(SELECT),
        () => tx.update(data('INSERT', 0)),
        () => tx.match().toArray(),
        () => tx.commit(),
      ])
        await this.fails(call(), InvalidInputError);
    }
    /** Send requests to a transaction without waiting for each, and perhaps end it. */
    async burst(store, { burst, end }) {
      const { tx, controller } = store.tx;
      const work = store.tx.quads;
      const checks = [];
      const remove = (gone) => {
        let removed = 0;
        for (const n of gone) removed += work.delete(n);
        return removed;
      };
      const insert = (ns) => {
        const before = work.size;
        for (const n of ns) work.add(n);
        return work.size - before;
      };
      const check = (promise, want) => checks.push([promise, want]);
      for (const { op, n, ns } of burst) {
        if (op === 'add') check(tx.add(quad(n)), insert([n]) > 0);
        else if (op === 'delete') check(tx.delete(quad(n)), remove([n]) > 0);
        else if (op === 'addAll') check(tx.addAll(quads(ns)), BigInt(insert(ns)));
        else if (op === 'deleteAll') check(tx.deleteAll(quads(ns)), BigInt(remove(ns)));
        else if (op === 'removeMatching') {
          const gone = [...work].filter((m) => m % 2 === n % 2);
          check(tx.removeMatching(quad(n).subject), BigInt(remove(gone)));
        } else if (op === 'update') {
          insert([n]);
          check(
            tx.update(data('INSERT', n)).then(() => null),
            null,
          );
        } else if (op === 'match') check(read(tx.match()), sorted(work));
        else check(tx.query(SELECT).then(read), sorted(work));
      }
      if (end === null) {
        const results = await settled(Promise.all(checks.map(([promise]) => promise)), 'a burst');
        for (const [i, result] of results.entries())
          assert.deepEqual(result, checks[i][1], `request ${i} of a burst`);
        return;
      }
      const quiet = checks.map(([promise]) => promise.catch((error) => this.expected(error)));
      if (end === 'commit') {
        // the commit waits for the requests before it, whose results may end with it
        const receipt = await settled(tx.commit(), 'a commit');
        // a transaction that changed nothing makes no commit
        if (!receipt.committed) assert.deepEqual(sorted(work), sorted(store.quads));
        store.quads = work;
        for (const [i, result] of (await settled(Promise.all(quiet), 'a burst')).entries())
          if (!Array.isArray(checks[i][1]))
            assert.deepEqual(result, checks[i][1], `request ${i} before a commit`);
          else if (Array.isArray(result))
            assert.ok(
              result.every((n) => checks[i][1].includes(n)),
              'a read of other rows',
            );
      } else if (end === 'rollback') {
        await settled(Promise.all([tx.rollback(), tx.rollback()]), 'a rollback');
      } else {
        controller.abort(new InvalidInputError('stopped'));
        await assert.rejects(tx.interrupted, { message: 'stopped' });
        await settled(tx.rollback(), 'a rollback');
      }
      await settled(Promise.all(quiet), 'a burst');
      assert.equal(getEventListeners(controller.signal, 'abort').length, 0, 'a leaked listener');
      this.seen(`${end} of a transaction`);
      store.tx = undefined;
      tx.isEnded = true;
      await this.useEnded(tx);
    }
    expected(error) {
      if (!(error instanceof SparklesError) || error.name === 'InternalError') throw error;
      return error;
    }
    /** Start several calls and end their owner while they run. */
    async race({ calls, end, after }) {
      const name = 'race';
      const catalog = this.catalog;
      const ds = await catalog.create(name, { kind: backend.kind });
      const witness = await catalog.get(name);
      await ds.addAll(quads([0, 1, 2]));
      const controller = new AbortController();
      const tx = calls.some(({ op }) => op.startsWith('tx'))
        ? await ds.beginTransaction({ signal: controller.signal })
        : null;
      const written = [];
      const report = (n, promise) => {
        promise.catch(() => {});
        written.push([n, promise]);
      };
      const pages = { batchSize: 1 };
      const invoke = async ({ op }, i) => {
        const n = 100 + i;
        switch (op) {
          case 'add':
            return report(n, ds.add(quad(n)));
          case 'addAll':
            return report(n, ds.addAll([quad(n)]));
          case 'update':
            return report(n, ds.update(data('INSERT', n)));
          case 'query':
            return void (await ds.query(SELECT, pages));
          case 'match':
            return void (await ds.match().toArray());
          case 'unread':
            return void ds.match();
          case 'begin':
            return void (await ds.beginTransaction());
          case 'prepare':
            return void (await (await ds.prepare(SELECT)).select({}, pages));
          case 'hasAll':
            return void (await ds.hasAll(quads([0, 1])));
          case 'cloneToMemory':
            return void (await (await ds.cloneToMemory('copy')).close());
          case 'dump':
            return void (await ds.dumpToString({ format: 'nq' }));
          case 'txQuery':
            return void (await tx.query(SELECT, pages));
          case 'txMatch':
            return void (await tx.match().toArray());
          case 'txUnread':
            return void tx.match();
          case 'txAdd':
            return void (await tx.add(quad(n)));
          case 'txCommit':
            return void (await tx.commit());
        }
      };
      const running = calls.map(async (call, i) => {
        await steps(call.after);
        try {
          await invoke(call, i);
        } catch (error) {
          this.expected(error);
        }
      });
      await steps(after);
      if (end === 'commit') await tx?.commit().catch((error) => this.expected(error));
      else if (end === 'rollback') await tx?.rollback();
      else if (end === 'abort') controller.abort(new InvalidInputError('stopped'));
      else if (end === 'catalog') await settled(catalog.close(), 'the close of a catalog');
      const closed = ds.close();
      await settled(closed, 'the close of a dataset');
      await settled(Promise.all(running), 'a call of a closed dataset');
      const outcomes = await settled(
        Promise.allSettled(written.map(([, promise]) => promise)),
        'a write of a closed dataset',
      );
      for (const { reason } of outcomes) if (reason) this.expected(reason);
      if (end === 'catalog') return;
      // what a call reported is what the dataset holds
      const holds = new Set(await read(witness.match()));
      written.forEach(([n], i) =>
        assert.equal(holds.has(n), outcomes[i].status === 'fulfilled', 'a write and its report'),
      );
      // and the writer is free
      await settled(witness.addAll([quad(7)], { noWait: true }), 'a later write');
      await witness.close();
    }
  }

  return property(sequences(backend.steps), race, async (list, last, cx) => {
    const unhandled = [];
    const onUnhandled = (error) => unhandled.push(error);
    process.on('unhandledRejection', onUnhandled);
    const running = timers();
    const trial = new Trial();
    trial.catalog = await backend.openCatalog();
    trial.repository = await backend.openRepository();
    try {
      trial.adopt(Dataset.memory(), { quads: new Set() });
      for (const s of list) await settled(trial.step(s), s.op);
      // what the handles read agrees at the end, also for the ones that did not write
      for (const { ds, store } of trial.live)
        assert.deepEqual(await read(ds.match()), sorted(store.quads));
      for (const { store } of trial.live) await store.tx?.tx.rollback();
      await trial.race(last);
      for (const handle of trial.dead) await trial.useClosed(handle);
    } finally {
      const closing = [...trial.live.map(({ ds }) => ds.close()), trial.catalog.close()];
      await settled(Promise.all(closing), 'the last close');
      await trial.repository.close();
      await backend.clean?.();
      await turn();
      await turn();
      process.off('unhandledRejection', onUnhandled);
    }
    assert.deepEqual(unhandled, [], 'an unhandled rejection');
    assert.equal(timers(), running, 'a leaked timer');
    backend.leaks?.();
    for (const event of trial.events) cx.collect(event);
  });
}
