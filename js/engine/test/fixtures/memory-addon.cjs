'use strict';
// A stand-in for the native addon, for tests of the TypeScript wrappers alone. Loading it
// through SPARKLES_NODE_NATIVE needs no Rust build.
//
// It keeps quads in memory and speaks the addon's wire forms: JSON options, the term table of
// `TermCache` and the binary result batches. It reads only the few queries and updates that
// the tests send. `control.wait` sets when a native answer arrives, and `control.log` holds
// every call with its wire arguments.

const control = { log: [], wait: () => new Promise((resolve) => setImmediate(resolve)) };
exports.control = control;

const fail = (kind, message, details = {}) => {
  throw new Error(JSON.stringify({ kind, message, details }));
};
const cancelled = () => fail('CancelledError', 'Operation cancelled');

class Cancellation {
  #listeners = new Set();
  cancelled = false;
  cancel() {
    this.cancelled = true;
    for (const listener of this.#listeners) listener();
  }
  describe() {
    return 1;
  }
  /** Settle as `promise` does, or fail once the token is cancelled. */
  async race(promise) {
    if (this.cancelled) cancelled();
    let listener;
    const stopped = new Promise((resolve) => {
      listener = resolve;
      this.#listeners.add(listener);
    });
    try {
      const value = await Promise.race([promise, stopped]);
      if (this.cancelled) cancelled();
      return value;
    } finally {
      this.#listeners.delete(listener);
    }
  }
}
const answer = (cancel) => (cancel ? cancel.race(control.wait()) : control.wait());

// ------------------------------------------------------------------------------- terms ----

/** The terms that a dataset's `TermCache` numbered. */
class Terms {
  table = new Map();
  /** The rows of a request, whose missing terms are null. */
  read(text, data) {
    if (data[0] & 1) this.table.clear();
    const [, entries, rows, width] = data;
    const local = [null];
    const cell = (id) => {
      if (id === 0) return null;
      const term = id >>> 31 ? this.table.get(id & 0x7fffffff) : local[id];
      return term ?? fail('InternalError', `Unknown term ${id}`);
    };
    for (let i = 1; i < entries; i++) {
      const [head, a, b, c] = data.subarray(4 + 4 * i, 8 + 4 * i);
      const kind = head & 0xff;
      let term;
      if (kind === 1) term = `I${text.slice(a, b)}`;
      else if (kind === 3) term = `L${cell(c).slice(1)} ${text.slice(a, b)}`;
      else if (kind === 7) term = 'G';
      else fail('UnsupportedError', `The stand-in has no terms of kind ${kind}`);
      local.push(term);
      if (head >>> 8) this.table.set(head >>> 8, term);
    }
    const at = 4 + 4 * entries;
    return Array.from({ length: rows }, (_, row) =>
      Array.from({ length: width }, (_, i) => cell(data[at + row * width + i])),
    );
  }
  handles(...ids) {
    return ids.map((id) => this.table.get(id & 0x7fffffff));
  }
}
/** The binary form of the rows of a result batch. */
function encode(rows, width, last) {
  const entries = [0, 0, 0, 0];
  const cells = [];
  const known = new Map();
  let text = '';
  const put = (term) => {
    if (known.has(term)) return known.get(term);
    let entry = [7, 0, 0, 0];
    if (term[0] === 'I') {
      entry = [1, text.length, text.length + term.length - 1, 0];
      text += term.slice(1);
    } else if (term[0] === 'L') {
      const space = term.indexOf(' ');
      const datatype = put(`I${term.slice(1, space)}`);
      const value = term.slice(space + 1);
      entry = [3, text.length, text.length + value.length, datatype];
      text += value;
    }
    const id = entries.length / 4;
    entries.push(...entry);
    known.set(term, id);
    return id;
  };
  for (const row of rows) for (const term of row) cells.push(put(term));
  const header = [entries.length / 4, rows.length, width, last ? 1 : 0];
  return { text, data: Uint32Array.from([...header, ...entries, ...cells]) };
}

// ------------------------------------------------------------------------------- store ----

let ids = 0;
const key = (quad) => quad.join('\n');
class Store {
  id = `store-${++ids}`;
  quads = new Map();
  seq = 0;
  writer = null;
  waiting = [];
  constructor(from) {
    if (from) this.quads = new Map(from.quads);
  }
  write(quads, insert, rows) {
    let changed = 0;
    for (const row of rows) {
      if (quads.has(key(row)) === insert) continue;
      changed++;
      if (insert) quads.set(key(row), row);
      else quads.delete(key(row));
    }
    return changed;
  }
  async lock(cancel, noWait) {
    while (this.writer) {
      if (noWait) fail('BusyError', 'The writer is busy');
      const free = new Promise((resolve) => this.waiting.push(resolve));
      await cancel.race(free);
    }
    return (this.writer = {});
  }
  unlock() {
    this.writer = null;
    for (const resolve of this.waiting.splice(0)) resolve();
  }
  receipt(inserted, deleted) {
    const commit = { seq: String(this.seq), kind: 'update', inserted, deleted };
    return { datasetId: this.id, committed: true, commit };
  }
  async commit(cancel, noWait, change) {
    await this.lock(cancel, noWait);
    try {
      await answer(cancel);
      const result = change(this.quads);
      this.seq++;
      return result;
    } finally {
      this.unlock();
    }
  }
}
const matches = (quads, [pattern]) =>
  [...quads.values()].filter((quad) => pattern.every((term, i) => !term || term === quad[i]));
const XSD_INTEGER = 'http://www.w3.org/2001/XMLSchema#integer';
/** `INSERT DATA { <s> <p> 1 }` and `DELETE DATA { … }`. */
function update(store, quads, text) {
  const [, verb, s, p, o] =
    /(INSERT|DELETE) DATA \{ <([^>]*)> <([^>]*)> (\d+) \}/.exec(text) ??
    fail('SparqlSyntaxError', 'The stand-in cannot read this update');
  const row = [`I${s}`, `I${p}`, `L${XSD_INTEGER} ${o}`, 'G'];
  const changed = store.write(quads, verb === 'INSERT', [row]);
  return verb === 'INSERT' ? [changed, 0] : [0, changed];
}

class NativeResult {
  static open = new Set();
  #rows;
  #first;
  #type;
  constructor(type, rows, first) {
    this.#type = type;
    this.#rows = rows;
    NativeResult.open.add(this);
    this.#first = first ? this.#take(...first) : null;
  }
  #take(maxRows) {
    const rows = this.#rows.splice(0, maxRows);
    const last = this.#rows.length === 0;
    // the native side frees a drained result with its last batch
    if (last) NativeResult.open.delete(this);
    return encode(rows, this.#type === 'quads' ? 4 : 3, last);
  }
  summary() {
    if (typeof this.#type === 'boolean')
      return JSON.stringify({ type: 'boolean', value: this.#type });
    return JSON.stringify({ type: this.#type, variables: ['s', 'p', 'o'] });
  }
  info() {
    return this.summary();
  }
  plan() {
    return null;
  }
  async stats() {
    return '{}';
  }
  takeFirst() {
    const first = this.#first;
    this.#first = null;
    return first;
  }
  async nextBatch(maxRows) {
    await answer();
    if (!NativeResult.open.has(this)) return null;
    return this.#take(maxRows);
  }
  async close() {
    NativeResult.open.delete(this);
  }
}
function select(quads, text, options) {
  const { firstBatch } = JSON.parse(options);
  if (text.startsWith('ASK')) {
    const result = new NativeResult(quads.size > 0, []);
    NativeResult.open.delete(result);
    return result;
  }
  const rows = [...quads.values()];
  if (text.startsWith('CONSTRUCT')) return new NativeResult('quads', rows, firstBatch);
  return new NativeResult(
    'bindings',
    rows.map((row) => row.slice(0, 3)),
    firstBatch,
  );
}
class ByteStream {
  contentType = 'text/plain';
  #chunks = ['a', 'b', 'c'];
  async next() {
    await answer();
    const chunk = this.#chunks.shift();
    return chunk === undefined ? null : Buffer.from(chunk);
  }
  close() {}
}

/** Parses any input to one quad. */
class NativeRdfParser {
  #cancel;
  #rows = 1;
  constructor(options, cancel) {
    control.log.push(['NativeRdfParser', options]);
    this.#cancel = cancel;
  }
  push() {
    return answer(this.#cancel);
  }
  end() {}
  async nextQuads() {
    await answer(this.#cancel);
    if (this.#rows-- <= 0) return null;
    const node = (value) => ({ termType: 'NamedNode', value });
    const graph = { termType: 'DefaultGraph', value: '' };
    const quad = { termType: 'Quad', value: '', subject: node('urn:s'), predicate: node('urn:p') };
    return [JSON.stringify({ ...quad, object: node('urn:o'), graph })];
  }
  close() {}
}
/** Serializes any quads to the text of a `ByteStream`. */
class NativeRdfSerializer {
  #bytes = new ByteStream();
  constructor(options) {
    control.log.push(['NativeRdfSerializer', options]);
  }
  async push() {}
  end() {}
  nextBytes() {
    return this.#bytes.next();
  }
  close() {}
}

class NativeTransaction {
  #store;
  #terms;
  #quads;
  #ended = false;
  constructor(store, terms) {
    this.#store = store;
    this.#terms = terms;
    this.#quads = new Map(store.quads);
  }
  #check() {
    if (this.#ended) fail('InvalidInputError', 'The native transaction has ended');
  }
  writeHandles(insert, ...handles) {
    this.#check();
    return this.#store.write(this.#quads, insert, [this.#terms.handles(...handles)]);
  }
  write(insert, text, data) {
    this.#check();
    return this.#store.write(this.#quads, insert, this.#terms.read(text, data));
  }
  async query(text, options, cancel) {
    this.#check();
    const result = select(this.#quads, text, options);
    try {
      await answer(cancel);
    } catch (error) {
      await result.close();
      throw error;
    }
    return result;
  }
  async update(text, _options, cancel) {
    this.#check();
    await answer(cancel);
    this.#check();
    const [inserted, deleted] = update(this.#store, this.#quads, text);
    return JSON.stringify({ inserted, deleted });
  }
  async algorithmStats(_request, _options, cancel) {
    await answer(cancel);
    return '{}';
  }
  async matchedRequest(text, data, ...first) {
    this.#check();
    const rows = matches(this.#quads, this.#terms.read(text, data));
    await answer();
    return new NativeResult('quads', rows, first);
  }
  async removeMatching(text, data, cancel) {
    this.#check();
    const pattern = this.#terms.read(text, data);
    await answer(cancel);
    this.#check();
    const rows = matches(this.#quads, pattern);
    return String(this.#store.write(this.#quads, false, rows));
  }
  async end(commit) {
    this.#check();
    this.#ended = true;
    await answer();
    if (commit) {
      this.#store.quads = this.#quads;
      this.#store.seq++;
    }
    this.#store.unlock();
    return JSON.stringify(this.#store.receipt(0, 0));
  }
}

class NativeDataset {
  static open = new Set();
  #store;
  #terms = new Terms();
  constructor(store) {
    this.#store = store;
    NativeDataset.open.add(this);
  }
  static memory() {
    return new NativeDataset(new Store());
  }
  identity() {
    return this.#store.id;
  }
  contextIdentity() {
    return this.#store.id;
  }
  clonedJobs() {
    return null;
  }
  path() {
    return null;
  }
  async close() {
    await answer();
    NativeDataset.open.delete(this);
  }
  async count() {
    await answer();
    return String(this.#store.quads.size);
  }
  async countPattern() {
    await answer();
    return String(this.#store.quads.size);
  }
  matchedTerms(text, data, ...first) {
    const rows = matches(this.#store.quads, this.#terms.read(text, data));
    return rows.length <= first[0] ? encode(rows, 4, true) : new NativeResult('quads', rows, first);
  }
  async matchedRequest(text, data, ...first) {
    const rows = matches(this.#store.quads, this.#terms.read(text, data));
    await answer();
    return new NativeResult('quads', rows, first);
  }
  containsHandles(...handles) {
    return this.#store.quads.has(key(this.#terms.handles(...handles)));
  }
  containsTerms(text, data) {
    return this.#store.quads.has(key(this.#terms.read(text, data)[0]));
  }
  probes() {
    const terms = new Terms();
    const quads = new Map(this.#store.quads);
    return {
      async containsAllTerms(text, data) {
        const rows = terms.read(text, data);
        await answer();
        const bits = new Uint32Array(Math.ceil(rows.length / 32));
        rows.forEach((row, i) => (bits[i >>> 5] |= quads.has(key(row)) << (i & 31)));
        return bits;
      },
      close() {},
    };
  }
  async graphNames() {
    await answer();
    return [];
  }
  #writeOne(insert, row, cancel) {
    return this.#store.commit(
      cancel,
      false,
      (quads) => this.#store.write(quads, insert, [row]) > 0,
    );
  }
  async writeOneHandles(insert, s, p, o, g, cancel) {
    return this.#writeOne(insert, this.#terms.handles(s, p, o, g), cancel);
  }
  async writeOne(insert, text, data, cancel) {
    return this.#writeOne(insert, this.#terms.read(text, data)[0], cancel);
  }
  async query(text, options, cancel) {
    const result = select(this.#store.quads, text, options);
    try {
      await answer(cancel);
    } catch (error) {
      await result.close();
      throw error;
    }
    return result;
  }
  runQuery(_name, _params, _version, options, cancel) {
    return this.query('SELECT *', options, cancel);
  }
  async prepare(text) {
    await answer();
    const info = { kind: 'select', variables: ['s', 'p', 'o'], parameters: [], text };
    return {
      info: () => JSON.stringify(info),
      execute: (options, cancel) => {
        control.log.push(['execute', options]);
        return this.query(text, options, cancel);
      },
      close() {},
    };
  }
  async update(text, options, cancel) {
    const { noWait } = JSON.parse(options);
    const [inserted, deleted] = await this.#store.commit(cancel, noWait, (quads) =>
      update(this.#store, quads, text),
    );
    const receipt = this.#store.receipt(inserted, deleted);
    return JSON.stringify({ inserted, deleted, receipt });
  }
  async begin(options, cancel) {
    await this.#store.lock(cancel, JSON.parse(options).noWait);
    try {
      await answer(cancel);
    } catch (error) {
      this.#store.unlock();
      throw error;
    }
    return new NativeTransaction(this.#store, this.#terms);
  }
  async waitCommit(after, cancel) {
    await answer(cancel);
    return after;
  }
  async cloneMemory(_name, _options, cancel) {
    const store = new Store(this.#store);
    await answer(cancel);
    return new NativeDataset(store);
  }
  async branch() {
    await answer();
    return new NativeDataset(this.#store);
  }
  async admin(op, args, _options, cancel) {
    await answer(cancel);
    if (op === 'algo.queryText') return JSON.stringify('SELECT *');
    if (op === 'history.changes') {
      const next = Number(JSON.parse(args).after) + 1;
      const commits = next > 3 ? [] : [{ complete: true, commit: { seq: next }, changes: [] }];
      return JSON.stringify({ commits, next });
    }
    if (op === 'ontology.axioms') {
      const { offset } = JSON.parse(args);
      return JSON.stringify({ commit: 1, axioms: [{}], next: offset < 2 ? offset + 1 : null });
    }
    return '{}';
  }
  async backups(repository, op, args, _options, cancel) {
    const { name } = JSON.parse(args);
    if (op === 'create') {
      if (repository.saved.has(name)) fail('ConflictError', `Backup ${name} exists`);
      const store = new Store(this.#store);
      await answer(cancel);
      repository.saved.set(name, store);
      return JSON.stringify({ name });
    }
    await answer(cancel);
    if (op === 'list')
      return JSON.stringify([...repository.saved.keys()].map((name) => ({ name })));
    if (op === 'get') return JSON.stringify(repository.saved.has(name) ? { name } : null);
    if (op === 'delete') return JSON.stringify(repository.saved.delete(name));
    return '{}';
  }
  async loadStart(_options, cancel) {
    await answer(cancel);
    const store = this.#store;
    let inserted = 0;
    let stop;
    const stopped = new Promise((resolve) => (stop = resolve));
    return {
      // the worker commits at a chunk `commit`, before the input ends, as it does once a
      // compressed body is complete
      async push(bytes) {
        await answer(cancel);
        if (bytes.toString() !== 'commit') return;
        inserted = update(store, store.quads, 'INSERT DATA { <urn:s> <urn:p> 1 }')[0];
        store.seq++;
        await control.wait();
        stop();
      },
      async finish() {
        await (inserted ? control.wait() : answer(cancel));
        return JSON.stringify({ inserted, receipt: store.receipt(inserted, 0) });
      },
      stopped: () => stopped,
      abort() {},
    };
  }
  async loadBuffer(_input, _options, cancel) {
    await answer(cancel);
    return JSON.stringify({ inserted: '0', receipt: this.#store.receipt(0, 0) });
  }
  loadPaths(...args) {
    return this.loadBuffer(...args);
  }
  dumpStream() {
    return new ByteStream();
  }
  async dumpFile(_path, _options, cancel) {
    await answer(cancel);
    return '3';
  }
  async queryStream(_text, _options, cancel) {
    await answer(cancel);
    return new ByteStream();
  }
}

// ----------------------------------------------------------- catalogs and repositories ----

class NativeRepository {
  saved = new Map();
  async admin(op, args, cancel) {
    await answer(cancel);
    if (op !== 'list') return '{}';
    return JSON.stringify([...this.saved.keys()].map((name) => ({ name })));
  }
  close() {}
}
class NativeCatalog {
  #stores = new Map();
  #repositories = new Map();
  #reserve(name, store) {
    if (this.#stores.has(name)) fail('ConflictError', `Dataset ${name} exists`);
    this.#stores.set(name, store);
    return new NativeDataset(store);
  }
  #find(name) {
    return this.#stores.get(name) ?? fail('NotFoundError', `No dataset ${name}`);
  }
  async dataset(op, args) {
    const { name, to } = JSON.parse(args);
    await answer();
    switch (op) {
      case 'create':
        return this.#reserve(name, new Store());
      case 'get':
        return this.#stores.has(name) ? new NativeDataset(this.#stores.get(name)) : null;
      case 'rename': {
        const store = this.#find(name);
        const dataset = this.#reserve(to, store);
        this.#stores.delete(name);
        return dataset;
      }
      default:
        return fail('UnsupportedError', `The stand-in has no ${op}`);
    }
  }
  async admin(op, args) {
    const { name } = JSON.parse(args);
    await answer();
    if (op === 'list') return JSON.stringify([...this.#stores.keys()].map((name) => ({ name })));
    if (op !== 'delete') return '{}';
    return JSON.stringify(this.#stores.delete(name));
  }
  async cloneDataset(source, name, _options, cancel) {
    const store = new Store(this.#find(source));
    await answer(cancel);
    return this.#reserve(name, store);
  }
  async restore(repository, name, target, _options, cancel) {
    const saved = repository.saved.get(name) ?? fail('NotFoundError', `No backup ${name}`);
    await answer(cancel);
    return this.#reserve(target, new Store(saved));
  }
  async repository(name) {
    await answer();
    if (!this.#repositories.has(name)) this.#repositories.set(name, new NativeRepository());
    return this.#repositories.get(name);
  }
  async runPolicy(_policy, _options, cancel) {
    await answer(cancel);
    return '{}';
  }
  async applyRetention() {
    await answer();
    return '{}';
  }
  async reserve() {
    await answer();
    return { close() {} };
  }
  close() {}
}

/** Log the wire arguments of each call of a class. */
function logged(type) {
  for (const name of Object.getOwnPropertyNames(type.prototype)) {
    const { value } = Object.getOwnPropertyDescriptor(type.prototype, name);
    if (name === 'constructor' || typeof value !== 'function') continue;
    type.prototype[name] = function (...args) {
      const wire = args.filter((arg) => arg === null || typeof arg !== 'object');
      control.log.push([`${type.name}.${name}`, ...wire.map(String)]);
      return value.apply(this, args);
    };
  }
}
for (const type of [NativeDataset, NativeTransaction, NativeCatalog, NativeRepository])
  logged(type);

const opening =
  (name, make) =>
  async (...args) => {
    control.log.push([name, ...args.map(String)]);
    await answer();
    return make();
  };
/** What JavaScript opened and has not closed. */
control.open = () => ({ results: NativeResult.open.size, datasets: NativeDataset.open.size });
control.reset = () => {
  control.log = [];
  ids = 0;
  NativeResult.open.clear();
  NativeDataset.open.clear();
};
exports.Cancellation = Cancellation;
exports.NativeRdfParser = NativeRdfParser;
exports.NativeRdfSerializer = NativeRdfSerializer;
exports.NativeDataset = {
  memory: (options) => {
    control.log.push(['memory', options]);
    return NativeDataset.memory();
  },
  open: opening('openDataset', () => NativeDataset.memory()),
};
exports.NativeCatalog = {
  memory: () => new NativeCatalog(),
  open: opening('openCatalog', () => new NativeCatalog()),
};
exports.NativeRepository = {
  open: opening('openRepository', () => new NativeRepository()),
};
