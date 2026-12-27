import { adminOptions } from './admin-options.js';
import { EventEmitter } from 'node:events';
import {
  Administration,
  adminResult,
  evidenceResult,
  type AdminCall,
  type ClonedJobs,
  type DatasetInfo,
  type Configuration,
  type CommitChanges,
} from './admin.js';
export * from './admin.js';
export * as owl from './owl.js';
export * from './utilities.js';
export type { BackupPolicy, PolicyRun, RetentionReport, RetentionBackup } from './policy.js';
import { policyResult, type BackupPolicy, type PolicyRun, type RetentionReport } from './policy.js';
import { AsyncLocalStorage } from 'node:async_hooks';
import { Readable } from 'node:stream';
import { types as utilTypes } from 'node:util';
import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  LazyBindings,
  factory,
  encodeTerm,
  decodeTerm,
  addWireTerms,
  wireCells,
  resolveQueryOptions,
  snapshotDefaults,
  supportedOptions,
  updateKeys,
  type QueryDefaults,
  type DescribeCallback,
  type QueryAdministration,
  storedGraphName,
  nativeError,
  InvalidInputError,
  StorageError,
  UnsupportedError,
  CancelledError,
  BudgetExceededError,
  ConflictError,
  QueryTimeoutError,
  receiptOf,
  unsigned,
  type OperationOptions,
  type ProgressEvent,
  type QueryOptions,
  type UpdateOptions,
  type UpdateResult,
  type CommitReceipt,
  type SparqlDataset,
  type QueryResult,
  type BindingsResult,
  type QuadsResult,
} from '@sparkles-rdf/common';
export * from '@sparkles-rdf/common';

import {
  native,
  type NativeBatch,
  type NativeByteStream,
  type NativeCancellation,
  type NativeCatalog,
  type NativeDataset,
  type NativePreparedQuery,
  type NativeProgressCallback,
  type NativeRepository,
  type NativeReservationHandle,
  type NativeResult,
  type NativeTransaction,
} from './native.js';
import { setImmediate as yieldTurn } from 'node:timers/promises';
import { TermCache, quadBatches, type QuadInput } from './terms.js';
const transactionContext = new AsyncLocalStorage<ReadonlySet<string | symbol>>();
/** The term numbering of each native dataset, which every wrapper of it must share. */
const termCaches = new WeakMap<NativeDataset, TermCache>();
function termsOf(handle: NativeDataset) {
  let terms = termCaches.get(handle);
  if (!terms) termCaches.set(handle, (terms = new TermCache()));
  return terms;
}
const defaults = { batchSize: 8192, batchBytes: 1 << 20, longTransactionWarningMs: 30_000 };
/** rows of a match's first batch when it is computed on the JavaScript thread */
const INLINE_ROWS = 16;
/** the information of a quad scan, which `info()` would only repeat */
const scanInfo = { type: 'quads' };
/**
 * The settled answers of a call that finished on this thread, such as `has()` on a
 * dataset in memory. Handing out one settled promise saves making one per call.
 */
const settledTrue = Promise.resolve(true);
const settledFalse = Promise.resolve(false);
export interface EngineConfiguration {
  /** rows per streaming batch (default 8192) */
  batchSize?: number;
  /** bytes per streaming batch (default 1 MiB) */
  batchBytes?: number;
  /**
   * queries that may run at once in this process (default: the number of cores). Queries
   * already running keep their permits until they finish.
   */
  maxConcurrentQueries?: number;
  /**
   * milliseconds before an open write transaction emits a `process.emitWarning`
   * (`SPARKLES_LONG_TRANSACTION`, default 30,000; 0 disables the warning).
   */
  longTransactionWarningMs?: number;
}
export function configure(options: EngineConfiguration) {
  supportedOptions('Configure', options, [
    'batchSize',
    'batchBytes',
    'maxConcurrentQueries',
    'longTransactionWarningMs',
  ]);
  for (const key of ['batchSize', 'batchBytes', 'maxConcurrentQueries'] as const) {
    const value = options[key];
    if (value !== undefined && (!Number.isSafeInteger(value) || value <= 0 || value > 0xffff_ffff))
      throw new InvalidInputError(`${key} must be a positive 32-bit integer`);
  }
  if (
    options.longTransactionWarningMs !== undefined &&
    (!Number.isSafeInteger(options.longTransactionWarningMs) ||
      options.longTransactionWarningMs < 0)
  )
    throw new InvalidInputError('longTransactionWarningMs must be a nonnegative integer');
  if (options.maxConcurrentQueries !== undefined) {
    try {
      native.setMaxConcurrentQueries(options.maxConcurrentQueries);
    } catch (e) {
      throw nativeError(e);
    }
  }
  for (const key of ['batchSize', 'batchBytes', 'longTransactionWarningMs'] as const)
    if (options[key] !== undefined) defaults[key] = options[key]!;
}
export interface DatasetOptions {
  queryDefaults?: QueryDefaults;
  readOnly?: boolean;
  unionDefaultGraph?: boolean;
  cacheBytes?: number;
  /**
   * Whether concurrent commits of a persistent dataset share one synchronization (group
   * commit). On by default. Each commit is still acknowledged only once it is durable.
   */
  groupCommit?: boolean;
  /**
   * Catalog only: the bytes of estimated memory that all of the catalog's queries may
   * hold together. A query that the pool cannot cover fails with a server-memory budget
   * error. Without it, only each query's own budget applies.
   */
  totalQueryMemoryBytes?: number;
}
function datasetWire({ queryDefaults: _defaults, ...options }: DatasetOptions) {
  return JSON.stringify(options);
}
export interface LoadOptions extends UpdateOptions {
  /** Hand ownership of a full private ArrayBuffer to load, detaching all views. */
  transfer?: boolean;
  format?: string;
  baseIri?: string;
  toGraph?: RDF.NamedNode;
  compression?: string;
  lenient?: boolean;
}
function checkLoadOptions(options: LoadOptions) {
  supportedOptions('Load', options, [
    'signal',
    'timeout',
    'onProgress',
    'baseIri',
    'format',
    'lenient',
    'compression',
    'toGraph',
    'transfer',
    'noWait',
    'message',
    'ifHead',
    'dryRun',
  ]);
  if (options.dryRun) throw new UnsupportedError('Load dryRun is unsupported; use update dryRun');
  if (options.transfer !== undefined && typeof options.transfer !== 'boolean')
    throw new InvalidInputError('transfer must be boolean');
  if (
    options.toGraph !== undefined &&
    (options.toGraph?.termType !== 'NamedNode' || typeof options.toGraph.value !== 'string')
  )
    throw new InvalidInputError('toGraph must be a named node');
  if (options.timeout === 0) throw new QueryTimeoutError();
  if (options.timeout !== undefined && options.timeout > 0x7fff_ffff)
    throw new InvalidInputError('timeout must be a nonnegative 32-bit integer');
}
/** Controls of a result that is read as a byte stream. */
export interface ByteStreamOptions {
  /** The most bytes to emit. A longer stream fails with `BudgetExceededError`. */
  maxBytes?: number;
  /**
   * The size that the stream's chunks grow to, from 1 KiB to 4 MiB. The engine holds up
   * to three chunks ahead of the reader, and those of a query count towards its memory
   * budget. The default is 256 KiB for a dump and 64 KiB for a query.
   */
  chunkBytes?: number;
}
/** `maxBytes` bounds the encoded output. A dump to a file has no use for `chunkBytes`. */
export interface DumpOptions extends OperationOptions, ByteStreamOptions {
  format?: string;
  fromGraph?: RDF.NamedNode | RDF.DefaultGraph;
  compression?: string;
}
function byteLimit(maxBytes: number | undefined) {
  if (maxBytes !== undefined && (!Number.isSafeInteger(maxBytes) || maxBytes < 0))
    throw new InvalidInputError('maxBytes must be a non-negative safe integer');
  return maxBytes;
}
function chunkLimit(chunkBytes: number | undefined) {
  if (
    chunkBytes !== undefined &&
    (!Number.isInteger(chunkBytes) || chunkBytes < 1024 || chunkBytes > 4 * 1024 * 1024)
  )
    throw new InvalidInputError('chunkBytes must be an integer from 1024 to 4194304');
  return chunkBytes;
}
function dumpOptions(options: DumpOptions, textOnly = false) {
  const { fromGraph: graph, timeout } = options;
  if (
    graph !== undefined &&
    !(graph?.termType === 'DefaultGraph' && graph.value === '') &&
    !(graph?.termType === 'NamedNode' && typeof graph.value === 'string')
  )
    throw new InvalidInputError('fromGraph must be a named node or the default graph');
  return JSON.stringify({
    format: options.format,
    compression: options.compression,
    fromGraph: graph?.termType === 'DefaultGraph' ? null : graph?.value,
    textOnly,
    chunkBytes: chunkLimit(options.chunkBytes),
    // The engine keeps the deadline too, so that a busy event loop does not extend it and
    // a dump with no time at all never starts.
    timeout:
      Number.isInteger(timeout) && timeout! >= 0 && timeout! <= 0x7fff_ffff ? timeout : undefined,
  });
}
import { inputBytes, inputIterator, type RdfInput } from './rdf.js';
export type { RdfInput } from './rdf.js';
function makeProgress(onProgress?: (event: ProgressEvent) => void): {
  callback?: NativeProgressCallback;
  stop(): void;
} {
  if (onProgress === undefined) return { callback: undefined, stop() {} };
  if (typeof onProgress !== 'function') throw new TypeError('onProgress must be a function');
  let stopped = false;
  let last = 0;
  return {
    callback(fraction: number, message: string) {
      if (stopped || !Number.isFinite(fraction)) return;
      const clamped = Math.max(last, Math.min(1, fraction));
      last = clamped;
      try {
        const result: unknown = onProgress({ fraction: clamped, message });
        if (
          result !== null &&
          (typeof result === 'object' || typeof result === 'function') &&
          typeof (result as PromiseLike<unknown>).then === 'function'
        ) {
          Promise.resolve(result).catch(() => {});
        }
      } catch {
        // A throwing or rejecting progress consumer must not crash native callbacks or alter operation outcome.
      }
    },
    stop() {
      stopped = true;
    },
  };
}
/** The largest query text, in UTF-16 units, that a DESCRIBE callback's answer is read to. */
const DESCRIBE_TEXT = 1024 * 1024;
/** A name for an error message, which user code chooses and so is cut short. */
const shortName = (name: unknown) =>
  typeof name === 'string' && name ? name.slice(0, 100) : 'a value';
/**
 * A DESCRIBE callback as the native module calls it (see `NativeCancellation.describe`). It
 * never throws, and an error's text stays here, since it may hold the caller's data.
 */
function nativeDescribe(callback: DescribeCallback) {
  return (resource: string | null) => {
    if (resource === null) return 'e';
    try {
      const text: unknown = callback(decodeTerm(JSON.parse(resource)));
      if (typeof text === 'string')
        return text.length > DESCRIBE_TEXT
          ? 'ethe DESCRIBE callback returned more than 1 MiB of text'
          : `q${text}`;
      if (typeof (text as any)?.then === 'function') {
        Promise.resolve(text).catch(() => {});
        return 'ethe DESCRIBE callback returned a promise and must answer synchronously';
      }
      return `ethe DESCRIBE callback returned ${text === null ? 'null' : typeof text}, not a string`;
    } catch (error) {
      try {
        return `ethe DESCRIBE callback threw ${shortName((error as any)?.name)}`;
      } catch {
        return 'ethe DESCRIBE callback threw a value';
      }
    }
  };
}
const describeCallback = (options: QueryOptions | UpdateOptions) => {
  const describe = 'describe' in options ? options.describe : undefined;
  if (typeof describe === 'function') return describe;
  return typeof describe === 'object' ? describe?.handler : undefined;
};
/** The `jobs` option of a clone, which copies the job records only for `true`. */
function cloneJobs(operation: string, options: { jobs?: unknown }): boolean {
  if (!options || Object.prototype.toString.call(options) !== '[object Object]')
    throw new InvalidInputError(`${operation} options must be an object`);
  const { jobs } = options;
  if (jobs !== undefined && typeof jobs !== 'boolean')
    throw new InvalidInputError('jobs must be a boolean');
  return jobs === true;
}
/** `cancel` is the token of the query that the options are for, which owns its callback. */
function wireOptions(options: QueryOptions | UpdateOptions = {}, cancel?: NativeCancellation) {
  return JSON.stringify(wireObject(options, cancel));
}
function wireObject(options: QueryOptions | UpdateOptions, cancel?: NativeCancellation) {
  const { signal, onProgress: _onProgress, ...rest } = options;
  if ('inference' in options) {
    const limit = options.inference?.maxDerived;
    if (limit !== undefined && (!Number.isSafeInteger(limit) || limit <= 0))
      throw new InvalidInputError('maxDerived must be a positive safe integer');
  }
  const object: any = { ...rest };
  const describe = describeCallback(options);
  if (describe) {
    if (!cancel) throw new UnsupportedError('This operation does not support a DESCRIBE callback');
    const { handler: _handler, ...limits } =
      typeof object.describe === 'object' ? object.describe : ({} as any);
    object.describe = { ...limits, callback: cancel.describe(nativeDescribe(describe)) };
  }
  delete object.factory;
  delete object.answersWhenStopped;
  delete object.onProgress;
  if ('bindings' in options && options.bindings)
    object.bindings = Object.fromEntries(
      options.bindings instanceof Bindings
        ? Array.from(options.bindings, ([k, v]) => [k.value, encodeTerm(v)])
        : Object.entries(options.bindings).map(([k, v]) => [k, encodeTerm(v)]),
    );
  if ('ifHead' in options && options.ifHead !== undefined)
    object.ifHead = unsigned(options.ifHead, 'ifHead');
  if ('at' in options && options.at !== undefined)
    object.at =
      options.at instanceof Date
        ? 'time:' + options.at.toISOString()
        : typeof options.at === 'number' || typeof options.at === 'bigint'
          ? 'commit:' + unsigned(options.at, 'at')
          : options.at;
  if (
    options.timeout !== undefined &&
    (!Number.isSafeInteger(options.timeout) || options.timeout < 0)
  )
    throw new InvalidInputError('timeout must be a nonnegative integer');
  return object;
}
function updateResult(text: string): UpdateResult {
  const v = JSON.parse(text);
  return {
    ...v,
    inserted: BigInt(v.inserted),
    deleted: BigInt(v.deleted),
    receipt: receiptOf(v.receipt),
  };
}
/** A query's wire options, asking for the first batch to come with the result. */
function queryWireOptions(options: QueryOptions, cancel: NativeCancellation) {
  const object = wireObject(options, cancel);
  object.continueTerms = !options.factory;
  object.firstBatch = [
    options.batchSize ?? defaults.batchSize,
    options.batchBytes ?? defaults.batchBytes,
  ];
  return JSON.stringify(object);
}
const pattern = (
  s?: RDF.Term | null,
  p?: RDF.Term | null,
  o?: RDF.Term | null,
  g?: RDF.Term | null,
) => JSON.stringify([s, p, o, g].map((v) => (v == null ? null : encodeTerm(v))));

function resultInfo(handle: NativeResult) {
  const info = JSON.parse(handle.summary());
  if (!Object.hasOwn(info, 'plan')) {
    let cached: unknown;
    Object.defineProperty(info, 'plan', {
      get() {
        const raw = cached === undefined && handle.plan();
        if (raw) cached = JSON.parse(raw);
        return cached;
      },
    });
  }
  return info;
}

class PullResult<T> implements AsyncIterable<T>, AsyncIterator<T> {
  readonly type: 'bindings' | 'quads';
  readonly variables: RDF.Variable[];
  readonly size?: number;
  readonly timing: unknown;
  private info: any;
  get plan(): unknown {
    return this.info.plan;
  }
  private batch: T[] = [];
  /** the terms of the live dictionary by number, or their makers with a caller's factory */
  private dictionary: RDF.Term[] = [];
  private makers: (() => RDF.Term)[] = [];
  private dictionaryUnits = 0;
  /** the index in `batch` of the next item */
  private position = 0;
  /** the size of the batch being consumed, for the prefetch threshold */
  private batchLength = 0;
  /** `next()` calls queued or running, which a ready item must not overtake */
  private busy = 0;
  private names: string[] = [];
  /** the position of each variable name, shared by the rows when there are many names */
  private index?: Map<string, number>;
  /** the second batch, requested once half of the first one has been consumed */
  private prefetched?: Promise<T[] | null>;
  /** the batch after the last decoded one, still in its wire form */
  private ahead?: Promise<NativeBatch | null>;
  /** the caller has read past the first batch, so it is taken to read the result on */
  private reading = false;
  private exhausted = false;
  /** the native side freed the rows with the last batch, so closing needs no native call */
  private drained = false;
  private closed = false;
  private queue: Promise<unknown> = Promise.resolve();
  private abort = () => {
    void this.close();
  };
  constructor(
    private handle: NativeResult,
    private options: QueryOptions,
    private onClose: () => void = () => {},
    info: any = resultInfo(handle),
  ) {
    this.type = info.type;
    this.variables = (info.variables ?? []).map(factory.variable!);
    this.names = this.variables.map((v) => v.value);
    if (this.names.length > 4) this.index = new Map(this.names.map((name, i) => [name, i]));
    this.size = info.size;
    this.timing = info.timing;
    this.info = info;
    // A first batch that came with the result is decoded now, so that `next()` can hand
    // out its items at once.
    const first = handle.takeFirst();
    if (first) {
      this.batch = this.decode(first);
      this.batchLength = this.batch.length;
    }
    options.signal?.addEventListener('abort', this.abort, { once: true });
    if (options.signal?.aborted) this.abort();
  }
  [Symbol.asyncIterator]() {
    return this;
  }
  private request() {
    return this.handle.nextBatch(
      this.options.batchSize ?? defaults.batchSize,
      this.options.batchBytes ?? defaults.batchBytes,
    );
  }
  /**
   * Have the engine compute the next batch while this one is decoded and consumed. Only
   * its wire form is held, at most `batchBytes`, and the result has a single request in
   * flight. A caller that stops within the first batch never causes a third one.
   */
  private readAhead() {
    this.ahead = this.request();
    this.ahead.catch(() => {});
  }
  /** Pull and decode one batch, or `null` once the cursor is drained. */
  private async fetch(): Promise<T[] | null> {
    const pending = this.ahead;
    this.ahead = undefined;
    const value = this.handle.takeFirst() ?? (await (pending ?? this.request()));
    if (this.closed) return null;
    if (!value) return this.end();
    if (this.reading && !(value.data[3] & 1)) this.readAhead();
    return this.decode(value);
  }
  private end(): null {
    this.drained = true;
    return null;
  }
  /** The items of a batch in the binary form that `wireTerms` describes. */
  private decode({ text, data }: NativeBatch): T[] {
    const entries = data[0];
    const rows = data[1];
    const width = data[2];
    if (data[3] & 1) {
      this.exhausted = true;
      this.drained = true;
    }
    if (this.type === 'quads') return decodeQuads({ text, data }, this.options.factory) as T[];
    const base = data[3] >>> 1;
    if (!base) {
      this.dictionary = [];
      this.makers = [];
      this.dictionaryUnits = 0;
    }
    // Delta frames can be tiny while their references still name megabytes
    // of earlier lexical forms. Bound a shared slab by the whole live dictionary.
    this.dictionaryUnits += text.length;
    if (this.options.factory) return this.decodeWith(this.options.factory, { text, data });
    const slabRows = this.dictionaryUnits > 65536 ? 1 : 32;
    const dictionary = this.dictionary;
    addWireTerms(detachedText(text), data, dictionary);
    const out: T[] = new Array(rows);
    let cell = 4 + 4 * entries;
    // Only detached terms escape. Small slabs bound unrelated retention
    // when a consumer keeps a single binding past close or dictionary reset.
    for (let r = 0; r < rows;) {
      const count = Math.min(rows - r, slabRows);
      const cells = new Array<RDF.Term | undefined>(width * count);
      for (let i = 0; i < count; i++, r++) {
        for (let col = 0; col < width; col++) {
          const id = data[cell++];
          if (id) cells[i * width + col] = dictionary[id] ?? unknownTerm();
        }
        out[r] = new LazyBindings(this.names, cells, ownCell, i * width, this.index) as T;
      }
    }
    if (this.exhausted) this.dictionary = [];
    return out;
  }
  /** `decode` for bindings whose terms the caller's factory makes when they are read. */
  private decodeWith(make: RDF.DataFactory, { text, data }: NativeBatch): T[] {
    const rows = data[1];
    const width = data[2];
    const makers = this.makers;
    const getter = detachedCells(text, data, make, makers);
    const out: T[] = new Array(rows);
    for (let r = 0, cell = 4 + 4 * data[0]; r < rows; r++) {
      const cells = new Array<(() => RDF.Term) | undefined>(width);
      for (let col = 0; col < width; col++) {
        const id = data[cell++];
        if (id) cells[col] = makers[id] ?? getter(id);
      }
      out[r] = new LazyBindings(this.names, cells, readCell, 0, this.index) as T;
    }
    if (this.exhausted) this.makers = [];
    return out;
  }
  /** The next decoded item, asking for the following batch once half of this one is used. */
  private take(): T {
    const value = this.batch[this.position++];
    if (this.position >= this.batch.length) {
      this.batch = [];
      this.position = 0;
    }
    // Once half of the first batch has been consumed, ask for the next one, so that it is
    // computed while the caller works through the rest. Later ones are read ahead.
    if (
      !this.prefetched &&
      !this.ahead &&
      !this.exhausted &&
      this.batch.length - this.position <= this.batchLength / 2
    ) {
      const next = this.fetch().then((rows) => {
        if (!rows) this.exhausted = true;
        return rows;
      });
      next.catch(() => {});
      this.prefetched = next;
    }
    return value;
  }
  next(): Promise<IteratorResult<T>> {
    // An item already decoded is handed out at once, unless an earlier call is still
    // queued, which it must not overtake.
    if (this.busy === 0 && !this.closed && !this.options.signal?.aborted) {
      if (this.position < this.batch.length)
        return Promise.resolve({ done: false, value: this.take() });
      // A drained result that the native side already freed ends here, since closing
      // it needs no native call.
      if (this.exhausted && this.drained && !this.prefetched) {
        void this.close();
        return Promise.resolve({ done: true, value: undefined } as IteratorResult<T>);
      }
    }
    this.busy++;
    const task = this.queue.then(async () => {
      try {
        return await this.step();
      } finally {
        this.busy--;
      }
    });
    this.queue = task.catch(() => {});
    return task;
  }
  private async step(): Promise<IteratorResult<T>> {
    this.options.signal?.throwIfAborted();
    if (this.closed) return { done: true, value: undefined } as IteratorResult<T>;
    if (this.position >= this.batch.length) {
      let batch: T[] | null;
      try {
        const pending = this.prefetched;
        this.prefetched = undefined;
        batch = await (pending ?? (this.exhausted ? null : this.fetch()));
      } catch (e) {
        await this.close();
        throw nativeError(e);
      }
      this.options.signal?.throwIfAborted();
      if (this.closed) return { done: true, value: undefined } as IteratorResult<T>;
      if (!batch || !batch.length) {
        await this.close();
        return { done: true, value: undefined } as IteratorResult<T>;
      }
      if (this.batchLength > 0) {
        this.reading = true;
        if (!this.exhausted && !this.ahead) this.readAhead();
      }
      this.batch = batch;
      this.position = 0;
      this.batchLength = batch.length;
    }
    return { done: false, value: this.take() } as IteratorResult<T>;
  }
  async return(): Promise<IteratorResult<T>> {
    await this.close();
    return { done: true, value: undefined };
  }
  async close() {
    if (this.closed) return;
    this.closed = true;
    this.dictionary = [];
    this.makers = [];
    this.batch = [];
    this.position = 0;
    this.prefetched = undefined;
    this.ahead = undefined;
    this.options.signal?.removeEventListener('abort', this.abort);
    try {
      if (!this.drained) await this.handle.close();
    } finally {
      this.onClose();
    }
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
  async stats(): Promise<unknown> {
    return JSON.parse(await this.handle.stats());
  }
  async toArray() {
    const result: T[] = [];
    while (true) {
      // The items of a decoded batch are taken at once, so that a batch costs one wait
      // for the next rather than a promise per item. `next()` then fetches the next
      // batch, keeping its order with calls made elsewhere and its abort and close checks.
      if (this.busy === 0 && !this.closed && !this.options.signal?.aborted) {
        const batch = this.batch;
        for (let i = this.position; i < batch.length; i++) result.push(batch[i]);
        this.batch = [];
        this.position = 0;
      }
      const step = await this.next();
      if (step.done) return result;
      result.push(step.value);
    }
  }
  toStream(): Readable {
    return Readable.from(this);
  }
}

abstract class Queryable implements SparqlDataset {
  constructor(protected readonly queryDefaults: QueryDefaults) {}
  /** @internal Capture the limits once, including for prefetched batches. */
  batchLimits() {
    return {
      batchSize: this.queryDefaults.batchSize ?? defaults.batchSize,
      batchBytes: this.queryDefaults.batchBytes ?? defaults.batchBytes,
    };
  }
  protected queryOptions(options: QueryOptions) {
    const q = resolveQueryOptions(this.queryDefaults, options);
    if (q.execution === 'eager' && q.allowMaterialization === false)
      throw new UnsupportedError('Eager execution requires materialization');
    q.batchSize ??= defaults.batchSize;
    q.batchBytes ??= defaults.batchBytes;
    return q;
  }
  protected abstract read(text: string, options: QueryOptions): Promise<NativeResult>;
  abstract update(text: string, options?: UpdateOptions): Promise<UpdateResult>;
  protected result(
    handle: NativeResult,
    options: QueryOptions,
    info: any = resultInfo(handle),
  ): QueryResult {
    if (info.type === 'boolean') {
      handle.close();
      return { type: 'boolean', value: info.value, plan: info.plan, timing: info.timing };
    }
    return new PullResult(handle, options, undefined, info) as unknown as
      | BindingsResult
      | QuadsResult;
  }
  async query(text: string, options: QueryOptions = {}) {
    options = this.queryOptions(options);
    return this.result(await this.read(text, options), options);
  }
  async select(text: string, options: QueryOptions = {}): Promise<BindingsResult> {
    const r = await this.query(text, options);
    if (r.type !== 'bindings') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected SELECT query');
    }
    return r;
  }
  async ask(text: string, options: QueryOptions = {}) {
    const r = await this.query(text, options);
    if (r.type !== 'boolean') {
      await r.close();
      throw new InvalidInputError('Expected ASK query');
    }
    return r.value;
  }
  describe(text: string, options: QueryOptions = {}) {
    return this.construct(text, options);
  }
  async construct(text: string, options: QueryOptions = {}): Promise<QuadsResult> {
    const r = await this.query(text, options);
    if (r.type !== 'quads') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected CONSTRUCT or DESCRIBE query');
    }
    return r;
  }
  async queryBindings(text: string, options: QueryOptions = {}) {
    return Readable.from(await this.select(text, options));
  }
  async queryQuads(text: string, options: QueryOptions = {}) {
    return Readable.from(await this.construct(text, options));
  }
  queryBoolean(text: string, options: QueryOptions = {}) {
    return this.ask(text, options);
  }
  async queryVoid(text: string, options: UpdateOptions = {}) {
    await this.update(text, options);
  }
}

export class Dataset extends Queryable implements QueryAdministration {
  readonly id: string;
  /**
   * The counts of the job records that `cloneToMemory` or a catalog's `clone` copied into
   * this dataset with `jobs: true`, or null for any other dataset.
   */
  readonly clonedJobs: ClonedJobs | null;
  private closing = false;
  private closed = false;
  private closePromise?: Promise<void>;
  private operations = new Set<Promise<unknown>>();
  private tokens = new Set<any>();
  private transactions = new Set<Transaction>();
  private results = new Set<{ close(): Promise<void> }>();
  private preparedQueries = new Set<WeakRef<PreparedQuery>>();
  private preparedFinalizer = new FinalizationRegistry<WeakRef<PreparedQuery>>((ref) => {
    this.preparedQueries.delete(ref);
  });
  private family: string;
  private administration: Administration;
  /** @internal */ readonly terms: TermCache;
  private constructor(
    private handle: NativeDataset,
    public readonly path: string | null,
    public readonly options: DatasetOptions,
    family?: string,
  ) {
    super(snapshotDefaults(options.queryDefaults));
    this.options = { ...options, queryDefaults: this.queryDefaults };
    this.terms = termsOf(handle);
    this.id = handle.identity();
    const jobs = handle.clonedJobs();
    this.clonedJobs = jobs === null ? null : JSON.parse(jobs);
    this.family = family ?? this.id;
    this.administration = new Administration(
      this.admin.bind(this),
      (name) => this.branch(name),
      async (name, params, { version, ...request }) => {
        const options = this.queryOptions(request);
        return this.result(
          await this.run<NativeResult>(options, (cancel) =>
            this.handle.runQuery(
              name,
              JSON.stringify(params),
              version === undefined ? undefined : unsigned(version),
              queryWireOptions(options, cancel),
              cancel,
            ),
          ),
          options,
        );
      },
    );
  }
  /** @internal Native handles are never shared across JavaScript environments. */
  static fromNative(handle: NativeDataset, path: string | null, options: DatasetOptions) {
    return new Dataset(handle, handle.path() ?? path, options);
  }
  get prefixes() {
    return this.administration.prefixes;
  }
  get snapshots() {
    return this.administration.snapshots;
  }
  get history() {
    return this.administration.history;
  }
  get settings() {
    return this.administration.settings;
  }
  get mappings() {
    return this.administration.mappings;
  }
  /** The OWL 2 ontology of the dataset's graphs (spec F21). */
  get ontology() {
    return this.administration.ontology;
  }
  runMapping(
    text: string,
    options: import('./admin.js').MappingInputs &
      UpdateOptions & { kind?: string; graph?: string } = {},
  ) {
    return this.admin<import('./admin.js').MappingRun>(
      'runMapping',
      { ...options, text },
      options,
      true,
    );
  }
  get jobs() {
    return this.administration.jobs;
  }
  get gate() {
    return this.administration.gate;
  }
  get views() {
    return this.administration.views;
  }
  /** Follow the snapshot and subsequent changes until abort, return or dataset close. */
  live(
    query: string,
    options: { after?: number | bigint; signal?: AbortSignal } = {},
  ): AsyncIterableIterator<import('./admin.js').LiveEvent> {
    const { signal, after } = options;
    let stopped = false;
    let handle: Awaited<ReturnType<NativeDataset['live']>> | undefined;
    const close = () => {
      stopped = true;
      handle?.close();
      handle = undefined;
      signal?.removeEventListener('abort', close);
      this.results.delete(owner);
    };
    const owner = { close: async () => close() };
    const open = () =>
      this.run({ signal }, () =>
        this.handle.live(query, after === undefined ? undefined : unsigned(after)),
      );
    const register = () => {
      this.check();
      this.results.add(owner);
      signal?.addEventListener('abort', close, { once: true });
    };
    let pending = false;
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      async next() {
        if (pending) throw new InvalidInputError('A live read is already pending');
        pending = true;
        try {
          signal?.throwIfAborted();
          if (stopped) return { done: true, value: undefined };
          if (!handle) {
            handle = await open();
            if (stopped) {
              close();
              return { done: true, value: undefined };
            }
            register();
            signal?.throwIfAborted();
          }
          const raw = await handle.nextEvent();
          signal?.throwIfAborted();
          if (raw == null || stopped) {
            close();
            return { done: true, value: undefined };
          }
          const event = adminResult(JSON.parse(raw));
          if (event.from !== undefined) event.from = BigInt(event.from);
          return { done: false, value: event };
        } catch (e) {
          close();
          if (signal?.aborted) throw signal.reason;
          throw nativeError(e);
        } finally {
          pending = false;
        }
      },
      async return() {
        close();
        return { done: true, value: undefined };
      },
    };
  }
  get queries() {
    return this.administration.queries;
  }
  /**
   * Graph algorithms: `run` returns the rows of a request such as
   * `{ algorithm: 'pageRank', projection: { predicates: ['http://ex.org/knows'] } }`,
   * `stats` its summary, and `runWrite` writes the results back to a graph in batched
   * commits. `projections` holds the named projections of the dataset.
   */
  get algorithms() {
    const admin = this.administration.algorithms;
    return {
      ...admin,
      run: async (request: Configuration, options: QueryOptions = {}) =>
        this.query(await admin.queryText(request, false), options),
    };
  }
  /**
   * The graph overview: `groups` groups the instances of a class, or of a group from an
   * earlier answer, and counts the edges between the groups.
   */
  get graph() {
    return this.administration.graph;
  }
  get branches() {
    return this.administration.branches;
  }
  get indexes() {
    return this.administration.indexes;
  }
  get reasoning() {
    return this.administration.reasoning;
  }
  get validation() {
    return this.administration.validation;
  }
  /** Evidence management, reference resolution and valid-time projection (C25 and C27). */
  get evidence() {
    return this.administration.evidence;
  }
  /** In-process C17 memory operations with the MCP argument names. */
  get agentMemory() {
    return this.administration.agentMemory;
  }
  private async admin<T>(
    op: string,
    args: Configuration = {},
    options: UpdateOptions = {},
    lock = true,
  ): Promise<T> {
    if (options.dryRun)
      throw new UnsupportedError(
        'Administration dryRun is unsupported; use branch previews or update dryRun',
      );
    if (options.ifHead !== undefined && op !== 'applyPatch')
      throw new UnsupportedError('ifHead is unsupported for this administration operation');
    if (op === 'algo.stats') {
      supportedOptions(op, options, [
        'timeout',
        'signal',
        'onProgress',
        'at',
        'includeInferred',
        'inference',
        'maxMemoryBytes',
      ]);
      const { at } = options as QueryOptions;
      if (
        at !== undefined &&
        !['number', 'bigint', 'string'].includes(typeof at) &&
        !(at instanceof Date)
      )
        throw new InvalidInputError('at must be a commit, date or snapshot reference');
    } else if (op === 'explain' || op === 'graph.groups' || op === 'graphql.execute') {
      supportedOptions(op, options, [
        'timeout',
        'signal',
        'onProgress',
        'noWait',
        'unionDefaultGraph',
        'includeInferred',
        'inference',
        'baseIri',
        'prefixes',
        'noCache',
        'aggregateErrors',
        'maxRows',
        'maxRowsProduced',
        'maxMemoryBytes',
        ...(op === 'explain' ? ['at', 'bindings'] : []),
        'defaultGraph',
        'namedGraphs',
      ]);
    } else {
      supportedOptions(op, options, adminOptions(op, lock));
    }
    // Only these operations can return a valid answer after a stop request.
    const answersWhenStopped =
      (op === 'ontology.classify' && args.partial === true) ||
      [
        'memory.assertFacts',
        'evidence.configure',
        'evidence.propose',
        'evidence.review',
        'evidence.withdraw',
      ].includes(op);
    // Native compaction flushes final progress after publishing. That callback
    // can abort the signal or close the dataset before the promise settles.
    const runOptions = {
      ...options,
      answersWhenStopped,
      publishedWins:
        op === 'compact' || (lock && /^(jobs|gate|views)\.|^queries\.update$/.test(op)),
    };
    const encode = (v: unknown) =>
      JSON.stringify(v, (_, value) => (typeof value === 'bigint' ? value.toString() : value));
    const progress = makeProgress(options.onProgress);
    try {
      const value = JSON.parse(
        await this.run<string>(
          runOptions,
          (cancel) =>
            this.handle.admin(
              op,
              typeof args === 'string' ? args : encode(args),
              encode(wireObject(options)),
              cancel,
              progress.callback,
            ),
          // A projection pins a committed view and cannot use a transaction's private writes.
          lock || op === 'evidence.projectValidity',
        ),
      );
      if (op === 'graphql.execute') return value as T;
      if (op === 'history.prune' || op === 'reasoning.clear') return BigInt(value) as T;
      if (op.startsWith('evidence.')) return evidenceResult(value) as T;
      return adminResult(value) as T;
    } finally {
      progress.stop();
    }
  }

  info(options: OperationOptions = {}) {
    return this.admin<DatasetInfo>('info', {}, options, false);
  }
  async branch(name: string) {
    return new Dataset(
      await this.run<NativeDataset>({}, () => this.handle.branch(name)),
      this.path,
      this.options,
      this.family,
    );
  }
  stats(options: OperationOptions & { at?: string } = {}) {
    return this.admin<Configuration>('stats', { at: options.at }, options, false);
  }
  async explain(query: string, options: QueryOptions = {}) {
    const { onProgress, ...read } = options;
    options = { ...resolveQueryOptions({}, read), onProgress };
    const result = await this.admin<{ text: string; plan: Configuration }>(
      'explain',
      { query },
      options,
      false,
    );
    return { ...result, algebra: result.text };
  }
  clearCache() {
    return this.admin<void>('clearCache', {}, {}, false);
  }
  applyPatch(patch: string, options: UpdateOptions = {}) {
    return this.admin<UpdateResult>('applyPatch', { patch }, options, true);
  }
  get schema() {
    const call = this.admin.bind(this);
    return {
      classes: (o: OperationOptions & { at?: string; cursor?: string; limit?: number } = {}) =>
        call<Configuration>('schema.classes', { ...o }, o, false),
      predicates: (o: OperationOptions & { at?: string; cursor?: string; limit?: number } = {}) =>
        call<Configuration>('schema.predicates', { ...o }, o, false),
      diff: (from: string, o: OperationOptions & { at?: string; limit?: number } = {}) =>
        call<Configuration>('schema.diff', { from, ...o }, o, false),
      report: (o: OperationOptions & { limit?: number } = {}) =>
        call<Configuration>('schema.report', { ...o }, o, false),
      profiles: (o: OperationOptions & { classes?: string[] } = {}) =>
        call<Configuration>('schema.profiles', { ...o }, o, false),
      draftShapes: (o: OperationOptions & { support?: number } = {}) =>
        call<Configuration>('schema.draftShapes', { ...o }, o, false),
      constraints: (o?: OperationOptions) =>
        call<Configuration>('schema.constraints', {}, o, false),
    };
  }
  get graphql() {
    const call = this.admin.bind(this);
    return {
      get: (version?: number | bigint, o?: OperationOptions) =>
        call<Configuration | null>(
          'graphql.get',
          { version: version === undefined ? undefined : unsigned(version) },
          o,
          false,
        ),
      versions: (o?: OperationOptions) => call<Configuration[]>('graphql.versions', {}, o, false),
      sdl: (o?: OperationOptions) => call<string | null>('graphql.sdl', {}, o, false),
      put: (config: Configuration, o?: UpdateOptions) =>
        call<Configuration>('graphql.put', { config }, o, true),
      reset: (o: UpdateOptions & { ifVersion?: number | bigint } = {}) =>
        call<boolean>(
          'graphql.reset',
          { ifVersion: o.ifVersion === undefined ? undefined : unsigned(o.ifVersion) },
          o,
          true,
        ),
      execute: (query: string, variables: Configuration = {}, o?: QueryOptions) =>
        call<Configuration>('graphql.execute', { query, variables }, o, true),
      draft: (name = 'dataset', o?: OperationOptions) =>
        call<Configuration>('graphql.draft', { name }, o, false),
    };
  }
  compact(options: UpdateOptions & { maxMemoryBytes?: number } = {}) {
    return this.admin<void>('compact', {}, options, true);
  }
  /**
   * Copy one snapshot into a new in-memory dataset. `jobs: true` also copies the job records
   * under new ids with their unfinished work paused, and `clonedJobs` of the clone counts
   * them. It needs every graph of the head of the main branch.
   */
  async cloneToMemory(
    name = 'clone',
    options: QueryOptions & { graphs?: string[]; jobs?: boolean } = {},
  ) {
    supportedOptions('Clone', options, ['signal', 'timeout', 'onProgress', 'graphs', 'at', 'jobs']);
    cloneJobs('Clone', options);
    const progress = makeProgress(options.onProgress);
    try {
      return Dataset.fromNative(
        await this.run<NativeDataset>(
          options,
          (cancel) =>
            this.handle.cloneMemory(name, wireOptions(options), cancel, progress.callback),
          true,
        ),
        null,
        this.options,
      );
    } finally {
      progress.stop();
    }
  }
  /**
   * Copy one snapshot into a new database directory. `jobs: true` also copies the job
   * records under new ids with their unfinished work paused, and resolves to their counts.
   * A clone without them resolves to null.
   */
  cloneTo(path: string, options: UpdateOptions & { jobs: true }): Promise<ClonedJobs>;
  cloneTo(path: string, options?: UpdateOptions & { jobs?: false }): Promise<void>;
  cloneTo(path: string, options?: UpdateOptions & { jobs?: boolean }): Promise<ClonedJobs | null>;
  // `ReturnType`, `call`, `apply` and `bind` read the last overload, which stays the one of a
  // clone without job records.
  cloneTo(path: string, options?: UpdateOptions & { jobs?: false }): Promise<void>;
  async cloneTo(
    path: string,
    options: UpdateOptions & { jobs?: boolean } = {},
  ): Promise<ClonedJobs | null | void> {
    const jobs = cloneJobs('cloneTo', options);
    return this.admin<ClonedJobs | null>('cloneTo', { path, jobs }, options, true);
  }
  /** Write a compressed N-Quads archive into a directory and return the file path. */
  backup(path: string, options: UpdateOptions = {}) {
    if (typeof path !== 'string' || !path)
      throw new InvalidInputError('An archive needs an output directory');
    return this.admin<string>('backup', { path }, options, true);
  }
  /** Manage named backups in a repository opened with Repository.open(). */
  backups(repository: Repository) {
    if (!(repository instanceof Repository))
      throw new InvalidInputError('Expected an open backup repository');
    const ds = this;
    const call = async <T>(
      op: string,
      args: Configuration = {},
      o: UpdateOptions = {},
    ): Promise<T> => {
      if (o.dryRun || o.ifHead !== undefined)
        throw new UnsupportedError('Backup operations do not support dryRun or ifHead');
      const progress = makeProgress(o.onProgress);
      try {
        const value = await ds.run<string>(
          o,
          (cancel) =>
            ds.handle.backups(
              repository.nativeHandle(),
              op,
              JSON.stringify(args),
              wireOptions(o),
              cancel,
              progress.callback,
            ),
          !['list', 'get', 'verify'].includes(op) || op === 'create',
        );
        return adminResult(JSON.parse(value));
      } finally {
        progress.stop();
      }
    };
    return {
      create: (
        name: string,
        options: UpdateOptions & { note?: string; datasetName?: string } = {},
      ) => call<Configuration>('create', { name, ...options }, options),
      list: (o?: OperationOptions) => call<Configuration[]>('list', {}, o),
      get: (name: string, o?: OperationOptions) => call<Configuration | null>('get', { name }, o),
      delete: (name: string, o?: UpdateOptions) => call<boolean>('delete', { name }, o),
      verify: (name: string, o?: OperationOptions) => call<Configuration>('verify', { name }, o),
    };
  }
  source(): RDF.Source & {
    countQuads(
      s?: RDF.Term | null,
      p?: RDF.Term | null,
      o?: RDF.Term | null,
      g?: RDF.Term | null,
    ): Promise<number>;
  } {
    const ds = this;
    return {
      match(s, p, o, g) {
        return ds.match(s, p, o, g).toStream() as RDF.Stream;
      },
      async countQuads(s, p, o, g) {
        const n = await ds.countQuads(s, p, o, g);
        if (n > BigInt(Number.MAX_SAFE_INTEGER))
          throw new InvalidInputError('RDF/JS count exceeds safe integer range');
        return Number(n);
      },
    };
  }
  async countQuads(
    s?: RDF.Term | null,
    p?: RDF.Term | null,
    o?: RDF.Term | null,
    g?: RDF.Term | null,
  ) {
    return BigInt(await this.run<string>({}, () => this.handle.countPattern(pattern(s, p, o, g))));
  }
  store(): RDF.Store & {
    countQuads(
      s?: RDF.Term | null,
      p?: RDF.Term | null,
      o?: RDF.Term | null,
      g?: RDF.Term | null,
    ): Promise<number>;
  } {
    const ds = this;
    const completed = (f: () => Promise<unknown>) => {
      const events = new EventEmitter();
      queueMicrotask(() => {
        void f().then(
          () => events.emit('end'),
          (error) => events.emit('error', error),
        );
      });
      return events;
    };
    return {
      ...this.source(),
      import: (stream: RDF.Stream) =>
        completed(() => ds.addAll(stream as unknown as AsyncIterable<RDF.Quad>)),
      remove: (stream: RDF.Stream) =>
        completed(() =>
          ds.transaction((tx) => tx.deleteAll(stream as unknown as AsyncIterable<RDF.Quad>)),
        ),
      removeMatches: (s, p, o, g) =>
        completed(() => ds.transaction((tx) => tx.removeMatching(s, p, o, g))),
      deleteGraph: (graph) =>
        completed(() =>
          ds.clearGraph(typeof graph === 'string' ? factory.namedNode(graph) : graph),
        ),
    };
  }
  waitForCommit(after: number | bigint, options: OperationOptions = {}) {
    return this.run<string>(options, (cancel) =>
      this.handle.waitCommit(unsigned(after), cancel),
    ).then(BigInt);
  }
  changes(
    options: OperationOptions & {
      after?: number | bigint;
      maxCommits?: number;
      maxQuads?: number;
    } = {},
  ) {
    const ds = this;
    ds.check();
    const controller = new AbortController();
    let closed = false;
    let ending: Promise<void> | undefined;
    const signal = options.signal
      ? AbortSignal.any([options.signal, controller.signal])
      : controller.signal;
    const owner = { close: () => close() };
    this.results.add(owner);
    const generator: AsyncGenerator<CommitChanges, void, unknown> = (async function* () {
      let after = BigInt(unsigned(options.after ?? 0));
      try {
        while (true) {
          signal.throwIfAborted();
          const page = await ds.history.changes(after, { ...options, signal });
          for (const commit of page.commits) {
            if (!commit.complete)
              throw new BudgetExceededError(
                'Commit exceeds the change-feed quad limit; increase maxQuads',
                { commit: commit.commit.seq, after, maxQuads: options.maxQuads ?? 10000 },
              );
            signal.throwIfAborted();
            yield commit;
          }
          after = page.next;
          if (page.commits.length === 0) await ds.waitForCommit(after, { ...options, signal });
        }
      } finally {
        ds.results.delete(owner);
      }
    })();
    const close = () =>
      (ending ??= (async () => {
        closed = true;
        controller.abort(new CancelledError('Change feed closed'));
        try {
          await generator.return(undefined);
        } finally {
          ds.results.delete(owner);
        }
      })());
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      async next() {
        if (closed) return { done: true, value: undefined } as const;
        try {
          return await generator.next();
        } catch (e) {
          if (closed) return { done: true, value: undefined } as const;
          throw e;
        }
      },
      async return() {
        await close();
        return { done: true, value: undefined } as const;
      },
      close,
      async [Symbol.asyncDispose]() {
        await close();
      },
    };
  }

  static memory(options: DatasetOptions = {}) {
    return new Dataset(native.NativeDataset.memory(datasetWire(options)), null, options);
  }
  static async open(path: string, options: DatasetOptions = {}) {
    options = { ...options, queryDefaults: snapshotDefaults(options.queryDefaults) };
    try {
      return new Dataset(
        await native.NativeDataset.open(path, datasetWire(options)),
        path,
        options,
      );
    } catch (e) {
      throw nativeError(e);
    }
  }
  check(write = false) {
    if (this.closing || this.closed) throw new InvalidInputError('Dataset is closed');
    if (write && transactionContext.getStore()?.has(this.family))
      throw new ConflictError('Finish the open transaction or use tx for this operation');
  }
  run<T>(
    options: OperationOptions,
    operation: (cancel: NativeCancellation, signal: AbortSignal) => Promise<T>,
    write = false,
  ): Promise<T> {
    this.check(write);
    options.signal?.throwIfAborted();
    // The native token and the abort signal are made only for an operation that takes
    // them, which most small calls do not.
    const cancel = operation.length >= 1 ? new native.Cancellation() : undefined;
    const controller = operation.length >= 2 ? new AbortController() : undefined;
    // what stopped the operation first: the caller's signal or timeout, or the dataset
    let stopped: { reason: unknown; byCaller: boolean } | undefined;
    const stop = (reason: unknown, byCaller = true) => {
      if (stopped) return;
      stopped = { reason, byCaller };
      cancel?.cancel();
      controller?.abort(reason);
    };
    const owner = {
      cancel() {
        stop(new InvalidInputError('Dataset is closing'), false);
      },
    };
    this.tokens.add(owner);
    const abort = () => stop(options.signal?.reason);
    options.signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      options.timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            stop(new QueryTimeoutError());
          }, options.timeout);
    const task = (async () => {
      try {
        const value = await operation(cancel!, controller?.signal as AbortSignal);
        // a partial classification answers with what it proved when the caller's timeout
        // or signal stops it, but not when the dataset closes, and a write that the addon
        // reports done answers with its result, since it has published
        if (
          stopped &&
          !(stopped.byCaller && (options as { answersWhenStopped?: boolean }).answersWhenStopped) &&
          !(options as { publishedWins?: boolean }).publishedWins
        ) {
          const handle = value as any;
          if (handle && typeof handle.end === 'function') await handle.end(false);
          else if (handle && typeof handle.close === 'function') await handle.close();
          throw stopped.reason;
        }
        return value;
      } catch (e) {
        if (options.signal?.aborted) throw options.signal.reason;
        if (timedOut) throw new QueryTimeoutError();
        throw nativeError(e);
      } finally {
        if (timer) clearTimeout(timer);
        options.signal?.removeEventListener('abort', abort);
        this.tokens.delete(owner);
      }
    })();
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  /**
   * Parse and validate a SPARQL query once for repeated parameterized execution.
   *
   * Eager `SELECT`, `ASK`, and unbound `CONSTRUCT`/`DESCRIBE` executions (as well as
   * bound `SELECT`/`ASK` `auto` executions when materialization is allowed) reuse the
   * retained parsed AST (`timing.parseMs === 0`) while planning per execution against
   * the target snapshot. Scalar-bound `CONSTRUCT`/`DESCRIBE` executions, streaming
   * cursors, and unbound or strict `auto` executions re-parse from the prepared text
   * with the `baseIri` and `prefixes` fixed here.
   */
  async prepare(text: string, options: PrepareOptions = {}): Promise<PreparedQuery> {
    supportedOptions('Prepare', options, ['signal', 'timeout', 'baseIri', 'prefixes']);
    options = {
      baseIri: this.queryDefaults.baseIri,
      prefixes: this.queryDefaults.prefixes,
      ...options,
    };
    const handle = await this.run<NativePreparedQuery>(options, () =>
      this.handle.prepare(
        text,
        JSON.stringify({
          baseIri: options.baseIri,
          prefixes: options.prefixes,
        }),
      ),
    );
    let ref!: WeakRef<PreparedQuery>;
    const pq = new PreparedQuery(this, handle, () => {
      this.preparedQueries.delete(ref);
      this.preparedFinalizer.unregister(ref);
    });
    ref = new WeakRef(pq);
    this.preparedQueries.add(ref);
    this.preparedFinalizer.register(pq, ref, ref);
    return pq;
  }
  protected read(text: string, options: QueryOptions) {
    return this.run(options, (cancel) =>
      this.handle.query(text, queryWireOptions(options, cancel), cancel),
    );
  }
  /** @internal */
  async executePrepared(handle: NativePreparedQuery, options: QueryOptions): Promise<QueryResult> {
    options = this.queryOptions({ baseIri: undefined, prefixes: undefined, ...options });
    return this.run(options, (cancel) =>
      handle.execute(queryWireOptions(options, cancel), cancel),
    ).then((res) => this.result(res, options));
  }
  protected override result(
    handle: NativeResult,
    options: QueryOptions,
    info: any = resultInfo(handle),
  ): QueryResult {
    if (info.type === 'boolean') {
      handle.close();
      return { type: 'boolean', value: info.value, plan: info.plan, timing: info.timing };
    }
    const r = new PullResult<unknown>(handle, options, () => this.results.delete(r), info);
    this.results.add(r);
    return r as unknown as BindingsResult | QuadsResult;
  }
  async update(text: string, options: UpdateOptions = {}) {
    supportedOptions('Update', options, updateKeys);
    return updateResult(
      await this.run<string>(
        options,
        (cancel) => this.handle.update(text, wireOptions(options), cancel),
        true,
      ),
    );
  }
  async count() {
    return BigInt(await this.run<string>({}, () => this.handle.count()));
  }
  match(
    s?: RDF.Term | null,
    p?: RDF.Term | null,
    o?: RDF.Term | null,
    g?: RDF.Term | null,
  ): AsyncIterable<RDF.Quad> & { toArray(): Promise<RDF.Quad[]>; toStream(): Readable } {
    const limits = this.batchLimits();
    if (this.path === null) {
      // In memory, the scan and a first batch of a few rows take less time than a round
      // trip through the addon's pool, so they run here; later batches use the pool.
      this.check();
      let found: NativeBatch | NativeResult | null;
      try {
        const { text, data } = this.terms.pattern(s, p, o, g);
        try {
          found = this.handle.matchedTerms(
            text,
            data,
            Math.min(INLINE_ROWS, limits.batchSize),
            limits.batchBytes,
          );
        } catch (e) {
          this.terms.forget();
          throw e;
        }
      } catch (e) {
        return deferredQuads(Promise.reject(nativeError(e)));
      }
      // a match that the first batch holds whole needs no result object
      if (found && 'data' in found)
        return readyQuads(decodeQuads(found), () => this.closing || this.closed);
      if (found) return deferredQuads(this.result(found, limits, scanInfo) as QuadsResult);
    }
    return deferredQuads(this.matchOnPool(s, p, o, g));
  }
  private matchOnPool(
    s?: RDF.Term | null,
    p?: RDF.Term | null,
    o?: RDF.Term | null,
    g?: RDF.Term | null,
  ): Promise<QuadsResult> {
    const limits = this.batchLimits();
    return this.run<NativeResult>({}, () => {
      const { text, data } = this.terms.pattern(s, p, o, g);
      try {
        return this.handle.matchedRequest(text, data, limits.batchSize, limits.batchBytes);
      } catch (e) {
        this.terms.forget();
        throw e;
      }
    }).then((handle) => this.result(handle, limits, scanInfo) as QuadsResult);
  }
  has(quad: RDF.Quad): Promise<boolean> {
    if (this.path === null) {
      // In memory, a lookup takes microseconds, so it runs on this thread, and its
      // answer is a promise that is already settled.
      let found: boolean | null;
      try {
        this.check();
        const { text, data } = this.terms.encodeQuad(quad);
        try {
          found =
            text === null
              ? this.handle.containsHandles(data[0], data[1], data[2], data[3])
              : this.handle.containsTerms(text, data);
        } catch (e) {
          this.terms.forget();
          throw nativeError(e);
        }
      } catch (e) {
        return Promise.reject(e);
      }
      if (found !== null) return found ? settledTrue : settledFalse;
    }
    return this.hasMatch(quad);
  }
  /** Probe each quad in order, in bounded requests against one call-time snapshot. */
  async hasAll(
    quads: QuadInput,
    options: Pick<OperationOptions, 'signal' | 'timeout'> = {},
  ): Promise<boolean[]> {
    supportedOptions('hasAll', options, ['signal', 'timeout']);
    if (
      options.timeout !== undefined &&
      (!Number.isSafeInteger(options.timeout) ||
        options.timeout < 0 ||
        options.timeout > 0x7fff_ffff)
    )
      throw new InvalidInputError('timeout must be a nonnegative 32-bit integer');
    if (options.timeout === 0) throw new QueryTimeoutError();
    return this.run(options, async (_cancel, signal) => {
      const probes = this.handle.probes();
      const cache = new TermCache();
      const answers: boolean[] = [];
      try {
        for await (const batch of quadBatches(quads, this.batchLimits(), signal)) {
          signal.throwIfAborted();
          const { text, data } = cache.encode(batch);
          const bits = await probes.containsAllTerms(text, data);
          for (let i = 0; i < batch.length; i++)
            answers.push(((bits[i >>> 5] >>> (i & 31)) & 1) === 1);
        }
        return answers;
      } finally {
        probes.close();
      }
    });
  }
  private async hasMatch(quad: RDF.Quad) {
    for await (const _ of this.match(quad.subject, quad.predicate, quad.object, quad.graph))
      return true;
    return false;
  }
  add(quad: RDF.Quad): Promise<boolean> {
    return this.writeOne(true, quad);
  }
  delete(quad: RDF.Quad): Promise<boolean> {
    return this.writeOne(false, quad);
  }
  /**
   * Insert or remove one quad in a transaction of its own, which the addon runs and
   * commits in one call. A quad that does not encode, such as one with a literal
   * predicate, takes the general transaction path, which reports it as before.
   */
  private writeOne(insert: boolean, quad: RDF.Quad): Promise<boolean> {
    let request: ReturnType<TermCache['encodeQuad']>;
    try {
      this.check(true);
      request = this.terms.encodeQuad(quad);
    } catch {
      return this.transaction(async (tx) => (insert ? tx.add(quad) : tx.delete(quad))).then(
        ({ value }) => value,
      );
    }
    // Once the addon resolves, the write has committed, so a close that raced it does
    // not turn the result into an error. Closing still cancels a write that waits for
    // the writer or has not published.
    return this.run(
      { publishedWins: true } as OperationOptions,
      (cancel) => {
        try {
          const { data } = request;
          if (request.text === null)
            return this.handle.writeOneHandles(insert, data[0], data[1], data[2], data[3], cancel);
          return this.handle.writeOne(insert, request.text, data, cancel);
        } catch (e) {
          this.terms.forget();
          throw e;
        }
      },
      true,
    );
  }
  async addAll(quads: Iterable<RDF.Quad> | AsyncIterable<RDF.Quad>, options: UpdateOptions = {}) {
    return this.transaction((tx) => tx.addAll(quads), options).then(({ value, receipt }) => ({
      inserted: value,
      receipt,
    }));
  }
  async replace(quads: Iterable<RDF.Quad> | AsyncIterable<RDF.Quad>, options: UpdateOptions = {}) {
    const { value, receipt } = await this.transaction(async (tx) => {
      const deleted = await tx.removeMatching();
      const inserted = await tx.addAll(quads);
      return { inserted, deleted };
    }, options);
    return { ...value, receipt };
  }
  async clearGraph(graph: RDF.Term) {
    const { value: deleted, receipt } = await this.transaction((tx) =>
      tx.removeMatching(null, null, null, graph),
    );
    return { deleted, receipt };
  }
  async clear() {
    const { value: deleted, receipt } = await this.transaction((tx) => tx.removeMatching());
    return { deleted, receipt };
  }
  async graphs(): Promise<RDF.Term[]> {
    // each name is tagged with its kind, and is kept as it was stored
    const names = await this.run<string[]>({}, () => this.handle.graphNames());
    return names.map(storedGraphName);
  }
  async beginTransaction(options: UpdateOptions = {}): Promise<Transaction> {
    supportedOptions('Transaction', options, [
      'signal',
      'timeout',
      'noWait',
      'message',
      'ifHead',
      'dryRun',
    ]);
    if (options.dryRun)
      throw new UnsupportedError('Transaction dryRun is unsupported; use update dryRun');
    const started = performance.now();
    const handle = await this.run<NativeTransaction>(
      options,
      (cancel) => this.handle.begin(wireOptions(options), cancel),
      true,
    );
    const remaining = {
      ...options,
      timeout:
        options.timeout === undefined
          ? undefined
          : Math.max(0, options.timeout - Math.ceil(performance.now() - started)),
    };
    const tx = new Transaction(
      this,
      handle,
      remaining,
      () => this.transactions.delete(tx),
      this.family,
    );
    this.transactions.add(tx);
    return tx;
  }
  async transaction<T>(
    callback: (tx: Transaction) => T | Promise<T>,
    options: UpdateOptions = {},
  ): Promise<{ value: T; receipt: CommitReceipt }> {
    const tx = await this.beginTransaction(options);
    try {
      const value = await Promise.race([
        transactionContext.run(
          new Set([...(transactionContext.getStore() ?? []), this.family]),
          async () => callback(tx),
        ),
        tx.interrupted,
      ]);
      const receipt = await tx.commit();
      return { value, receipt };
    } catch (e) {
      await tx.rollback();
      throw e;
    }
  }
  async load(
    input: RdfInput,
    options: LoadOptions = {},
  ): Promise<{ inserted: bigint; receipt: CommitReceipt }> {
    checkLoadOptions(options);
    if (options.transfer && !(input instanceof Uint8Array))
      throw new UnsupportedError('transfer requires a whole Uint8Array input');
    if (input && typeof input === 'object' && 'path' in input)
      return this.loadFiles([input.path], options);
    const json = JSON.stringify({
      ...wireObject(options),
      toGraph: options.toGraph?.value,
    });
    const progress = makeProgress(options.onProgress);
    const held = typeof input === 'string' || input instanceof Uint8Array;
    const small =
      (typeof input === 'string' || input instanceof Uint8Array) && input.length <= 64 << 10;
    if (input instanceof Uint8Array) {
      this.check(true);
      options.signal?.throwIfAborted();
      const buffer = input.buffer;
      if ('detached' in buffer && buffer.detached)
        throw new InvalidInputError('RDF input is detached');
      if (options.transfer) {
        if (
          utilTypes.isSharedArrayBuffer(buffer) ||
          input.byteOffset ||
          input.byteLength !== buffer.byteLength
        )
          throw new InvalidInputError('transfer requires a full private ArrayBuffer');
        try {
          input = new Uint8Array(structuredClone(buffer, { transfer: [buffer] }));
        } catch {
          throw new InvalidInputError('RDF input buffer is not transferable');
        }
      } else if (!small || utilTypes.isSharedArrayBuffer(buffer)) {
        // Snapshot mutable input before the first await. Small private buffers
        // are already copied synchronously by the addon.
        input = new Uint8Array(input);
      }
    }
    if (small && (typeof input === 'string' || input instanceof Uint8Array)) {
      const whole = input;
      try {
        const result = JSON.parse(
          await this.run<string>(
            options,
            (cancel) => this.handle.loadBuffer(whole, json, cancel, progress.callback),
            true,
          ),
        );
        return { inserted: BigInt(result.inserted), receipt: receiptOf(result.receipt)! };
      } finally {
        progress.stop();
      }
    }
    try {
      return await this.run(
        options,
        async (cancel, signal) => {
          const upload = await this.handle.loadStart(json, cancel, progress.callback, held);
          // The worker can stop before the input ends: it fails on a bad prefix, or it
          // commits once a compressed body is complete. Each read of the input and each
          // push races that stop and the caller's abort. One subscription to each is held
          // for the whole upload, and only the step in flight is woken, so the handlers
          // a long upload retains do not grow with its number of chunks.
          let interrupt: Interrupt | undefined;
          let wake: ((value: Interrupt) => void) | undefined;
          const raise = (value: Interrupt) => {
            if (interrupt) return;
            interrupt = value;
            const waiter = wake;
            wake = undefined;
            waiter?.(value);
          };
          const guard = <T>(step: Promise<T>): Promise<T | Interrupt> => {
            if (interrupt) {
              void step.catch(() => {});
              return Promise.resolve(interrupt);
            }
            return new Promise<T | Interrupt>((resolve, reject) => {
              wake = resolve;
              step.then(
                (value) => {
                  if (wake === resolve) wake = undefined;
                  resolve(value);
                },
                (e: unknown) => {
                  if (wake === resolve) wake = undefined;
                  reject(e);
                },
              );
            });
          };
          const abort = () => {
            upload.abort();
            raise(ABORTED);
          };
          signal.addEventListener('abort', abort, { once: true });
          if (signal.aborted) abort();
          void upload.stopped().then(
            () => raise(WORKER_ENDED),
            () => raise(WORKER_ENDED),
          );
          let chunks: ReturnType<typeof inputIterator> | undefined;
          let inputEnded = false;
          try {
            chunks = inputIterator(input);
            stream: while (true) {
              if (signal.aborted) throw signal.reason;
              const next = await guard(Promise.resolve(chunks.next()));
              if (next === ABORTED) throw signal.reason;
              if (next === WORKER_ENDED) break;
              if (next.done) {
                inputEnded = true;
                break;
              }
              let empty = true;
              for (const bytes of inputBytes(next.value)) {
                empty = false;
                const pushed = await guard(
                  upload.push(Buffer.from(bytes)).then(
                    () => undefined,
                    // a push fails once the worker has dropped its receiver
                    () => WORKER_ENDED,
                  ),
                );
                if (pushed === ABORTED) throw signal.reason;
                if (pushed === WORKER_ENDED) break stream;
              }
              if (empty) await guard(yieldTurn());
            }
            // The worker's own answer is the load's: its receipt when it committed before
            // the input ended, or the error that stopped it.
            const result = JSON.parse(await upload.finish(progress.callback));
            return { inserted: BigInt(result.inserted), receipt: receiptOf(result.receipt)! };
          } catch (e) {
            upload.abort();
            await upload.finish().catch(() => {});
            throw e;
          } finally {
            signal.removeEventListener('abort', abort);
            if (!inputEnded && input instanceof Readable) {
              // a Node stream that has not ended is closed directly, since its iterator's
              // return queues behind a read that a stalled source never answers and can
              // reject with ABORT_ERR if raced with destroy()
              if (!input.readableEnded) input.destroy();
            } else if (chunks && !inputEnded) {
              try {
                void Promise.resolve(chunks.return?.()).catch(() => {});
              } catch {
                /* preserve the original failure */
              }
            }
          }
        },
        true,
      );
    } finally {
      progress.stop();
    }
  }
  async loadFiles(
    paths: string[],
    options: LoadOptions = {},
  ): Promise<{ inserted: bigint; receipt: CommitReceipt }> {
    checkLoadOptions(options);
    if (options.transfer) throw new UnsupportedError('File loads cannot transfer a buffer');
    const json = JSON.stringify({
      ...JSON.parse(wireOptions(options)),
      toGraph: options.toGraph?.value,
    });
    const progress = makeProgress(options.onProgress);
    try {
      const result = JSON.parse(
        await this.run<string>(
          options,
          (cancel) => this.handle.loadPaths(paths, json, cancel, progress.callback),
          true,
        ),
      );
      return { inserted: BigInt(result.inserted), receipt: receiptOf(result.receipt)! };
    } finally {
      progress.stop();
    }
  }
  private byteStream(
    options: OperationOptions,
    create: (cancel: NativeCancellation) => Promise<NativeByteStream> | NativeByteStream,
    maxBytes?: number,
    reportPartial = false,
  ) {
    const limit = byteLimit(maxBytes);
    this.check();
    const token = new native.Cancellation();
    let handle: NativeByteStream | undefined;
    let stopped = false;
    let emitted = 0;
    const active = this;
    let interruption: { reason: unknown } | undefined;
    let waiting: ((reason: unknown) => void) | undefined;
    const interrupt = (reason: unknown) => {
      interruption ??= { reason };
      waiting?.(interruption.reason);
    };
    // Settles with `work`, or rejects as soon as the stream is interrupted. The one wait
    // at a time replaces the last, where a race against a promise that lives as long as
    // the stream would leave a reaction behind for every chunk.
    const uninterrupted = <T>(work: Promise<T>) =>
      new Promise<T>((resolve, reject) => {
        work.then(resolve, reject);
        if (interruption) reject(interruption.reason);
        else waiting = reject;
      });
    const close = async () => {
      if (stopped) return;
      stopped = true;
      interrupt(new InvalidInputError('Dataset stream is closed'));
      token.cancel();
      if (handle) await handle.close();
      if (timer) clearTimeout(timer);
      options.signal?.removeEventListener('abort', abort);
      active.results.delete(owner);
    };
    const abort = () => {
      interrupt(options.signal?.reason);
      void close();
    };
    options.signal?.addEventListener('abort', abort, { once: true });
    const timer =
      options.timeout === undefined
        ? undefined
        : setTimeout(() => {
            interrupt(new QueryTimeoutError());
            void close();
          }, options.timeout);
    const owner = { close };
    this.results.add(owner);
    const open = async () => {
      try {
        options.signal?.throwIfAborted();
        if (interruption) throw interruption.reason;
        if (handle) return handle;
        const creating = Promise.resolve(create(token));
        void creating
          .then(async (late) => {
            if (stopped) await late.close();
          })
          .catch(() => {});
        handle = await uninterrupted(creating);
        return handle;
      } catch (e) {
        await close();
        throw nativeError(e);
      }
    };
    const stream = new ReadableStream<Uint8Array>(
      {
        async pull(controller) {
          try {
            const current = await open();
            const chunk = await uninterrupted(current.next());
            if (chunk === null) {
              await close();
              controller.close();
            } else {
              const bytes = emitted + chunk.byteLength;
              if (limit !== undefined && bytes > limit)
                throw new BudgetExceededError('Stream exceeds maxBytes', {
                  maxBytes: limit,
                  bytes,
                  bytesWritten: emitted,
                });
              controller.enqueue(ownBytes(chunk));
              emitted = bytes;
            }
          } catch (e) {
            await close();
            const error = nativeError(e);
            if (reportPartial && emitted > 0) {
              const message = `Dump failed after partial output (${emitted} bytes). ${error.message}`;
              const Failure =
                options.signal?.aborted || error instanceof CancelledError
                  ? CancelledError
                  : error instanceof QueryTimeoutError
                    ? QueryTimeoutError
                    : error instanceof BudgetExceededError
                      ? BudgetExceededError
                      : StorageError;
              const details = error instanceof BudgetExceededError ? error.details : {};
              const partial = new Failure(message, { ...details, bytesWritten: emitted });
              partial.cause = e;
              controller.error(partial);
            } else controller.error(error);
          }
        },
        async cancel() {
          await close();
        },
      },
      { highWaterMark: 0 },
    );
    return { stream, open };
  }
  private dumpStream(options: DumpOptions, textOnly: boolean, limit?: number) {
    const wire = dumpOptions(options, textOnly);
    const create = (cancel: NativeCancellation) => this.handle.dumpStream(wire, cancel);
    return this.byteStream(options, create, limit, true).stream;
  }
  dump(options: DumpOptions = {}) {
    return this.dumpStream(options, false, options.maxBytes);
  }
  /** Publish a dump at `path` once it is complete, or leave the path as it was. */
  async dumpToFile(path: string, options: DumpOptions = {}) {
    const maxBytes = byteLimit(options.maxBytes);
    const wire = JSON.stringify({ ...JSON.parse(dumpOptions(options)), maxBytes });
    // Read operation controls directly, including getters on the prototype.
    // Once native publication succeeds, a late abort cannot undo it.
    const { signal, timeout } = options;
    const controls = { signal, timeout, publishedWins: true };
    try {
      return BigInt(
        await this.run<string>(controls, (cancel) => this.handle.dumpFile(path, wire, cancel)),
      );
    } catch (error) {
      if (error !== signal?.reason && error instanceof StorageError && 'errno' in error.details) {
        error.details.path = path;
        error.message = `Cannot dump to ${path}. ${error.message}`;
      }
      throw error;
    }
  }
  /** Collect at most maxBytes of encoded output (64 MiB by default). */
  async dumpToString(options: DumpOptions & { maxBytes?: number } = {}) {
    const limit = byteLimit(options.maxBytes) ?? 64 * 1024 * 1024;
    const reader = this.dumpStream(options, true).getReader();
    const decoder = new TextDecoder();
    let bytes = 0;
    let text = '';
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) return text + decoder.decode();
        bytes += value.byteLength;
        if (bytes > limit) {
          await reader.cancel();
          throw new BudgetExceededError('Dump exceeds maxBytes', { maxBytes: limit, bytes });
        }
        text += decoder.decode(value, { stream: true });
      }
    } finally {
      reader.releaseLock();
    }
  }
  async queryToStream(
    text: string,
    options: QueryOptions & ByteStreamOptions & { accept?: string; format?: string } = {},
  ): Promise<ReadableStream<Uint8Array> & { contentType: string }> {
    const resolved = resolveQueryOptions(this.queryDefaults, options, [
      'accept',
      'format',
      'maxBytes',
      'chunkBytes',
    ]);
    // Read the stream's limits directly, as a dump does. The spread above leaves out
    // inherited and non-enumerable ones.
    const maxBytes = byteLimit(options.maxBytes);
    const chunkBytes = chunkLimit(options.chunkBytes);
    options = { ...resolved, maxBytes: undefined, chunkBytes };
    if (options.factory !== undefined)
      throw new UnsupportedError('queryToStream does not use a term factory');
    if (options.execution === 'eager' && options.allowMaterialization === false)
      throw new UnsupportedError('Eager execution requires materialization');
    const wire = describeCallback(options) ? undefined : wireOptions(options);
    const { stream, open } = this.byteStream(
      options,
      (cancel) => this.handle.queryStream(text, wire ?? wireOptions(options, cancel), cancel),
      maxBytes,
    );
    const { contentType } = await open();
    return Object.assign(stream, { contentType });
  }
  close(): Promise<void> {
    return (this.closePromise ??= (async () => {
      this.closing = true;
      for (const cancel of this.tokens) cancel.cancel();
      for (const ref of [...this.preparedQueries]) {
        const pq = ref.deref();
        if (pq) await pq.close();
      }
      this.preparedQueries.clear();
      await Promise.allSettled([...this.transactions].map((tx) => tx.rollback()));
      await Promise.allSettled([...this.results].map((r) => r.close()));
      await Promise.allSettled([...this.operations]);
      await this.handle.close();
      this.closed = true;
    })());
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}

export interface PrepareOptions extends OperationOptions {
  baseIri?: string;
  prefixes?: Record<string, string>;
}

export type PreparedQueryOptions = Omit<QueryOptions, 'baseIri' | 'prefixes'>;

/**
 * A SPARQL query parsed and validated once for repeated parameterized execution.
 *
 * Eager `SELECT`, `ASK`, and unbound `CONSTRUCT`/`DESCRIBE` executions (as well as
 * bound `SELECT`/`ASK` `auto` executions when materialization is allowed) reuse the
 * retained parsed AST (`timing.parseMs === 0`) while planning per execution against the
 * target snapshot. Scalar-bound `CONSTRUCT`/`DESCRIBE` executions, streaming cursors,
 * and unbound or strict `auto` executions re-parse from the prepared text with the
 * `baseIri` and `prefixes` fixed at `Dataset.prepare()` time.
 */
export class PreparedQuery {
  readonly kind: 'select' | 'ask' | 'construct' | 'describe';
  readonly variables: RDF.Variable[];
  readonly parameters: RDF.Variable[];
  readonly text: string;
  private closed = false;
  /** @internal */
  constructor(
    private ds: Dataset,
    private handle: NativePreparedQuery,
    private release: () => void,
  ) {
    const info = JSON.parse(handle.info());
    this.kind = info.kind;
    this.variables = (info.variables as string[]).map((v) => factory.variable!(v));
    this.parameters = (info.parameters as string[]).map((v) => factory.variable!(v));
    this.text = info.text;
  }
  private merge(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): QueryOptions {
    if (this.closed) throw new InvalidInputError('PreparedQuery is closed');
    return bindings !== undefined ? { ...options, bindings } : options;
  }
  async query(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<QueryResult> {
    return this.ds.executePrepared(this.handle, this.merge(bindings, options));
  }
  async select(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<BindingsResult> {
    const r = await this.query(bindings, options);
    if (r.type !== 'bindings') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected a SELECT query');
    }
    return r;
  }
  async ask(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<boolean> {
    const r = await this.query(bindings, options);
    if (r.type !== 'boolean') {
      await r.close();
      throw new InvalidInputError('Expected an ASK query');
    }
    return r.value;
  }
  describe(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<QuadsResult> {
    return this.construct(bindings, options);
  }
  async construct(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<QuadsResult> {
    const r = await this.query(bindings, options);
    if (r.type !== 'quads') {
      if ('close' in r) await r.close();
      throw new InvalidInputError('Expected a CONSTRUCT or DESCRIBE query');
    }
    return r;
  }
  async cursor(
    bindings?: Record<string, RDF.Term> | Bindings,
    options: PreparedQueryOptions = {},
  ): Promise<BindingsResult | QuadsResult> {
    if (options.execution !== undefined && options.execution !== 'streaming')
      throw new UnsupportedError('A prepared cursor requires streaming execution');
    const r = await this.query(bindings, { ...options, execution: 'streaming' });
    if (r.type === 'boolean')
      throw new InvalidInputError('ASK queries cannot be opened as a streaming cursor');
    return r;
  }
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.handle.close();
    this.release();
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}

/** What stops an upload before its input ends: the caller's abort or the worker's end. */
const ABORTED = Symbol('aborted');
const WORKER_ENDED = Symbol('worker ended');
type Interrupt = typeof ABORTED | typeof WORKER_ENDED;

/** A native chunk as bytes that a consumer may transfer, without a copy where it owns them. */
function ownBytes(chunk: Uint8Array): Uint8Array<ArrayBuffer> {
  const { buffer, byteOffset, byteLength } = chunk;
  // a small Buffer can be a part of memory that Node.js shares between many
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength !== byteLength)
    return new Uint8Array(chunk);
  return new Uint8Array(buffer, byteOffset, byteLength);
}

/** the longest batch text, in UTF-16 units, that a term may keep alive */
const PINNED_UNITS = 256;
// Sliced V8 strings can retain the entire dictionary. Decode independent ranges
// from a backing copy once per entry, including nested triple terms. Text that is all
// ASCII, as most is, gives strings of one byte per character. The text of a point lookup
// is shorter than the copy is worth, so its terms are slices that may retain it.
function detachedCells(
  text: string,
  data: Uint32Array,
  f?: RDF.DataFactory,
  cache?: (() => RDF.Term)[],
) {
  if (text.length <= PINNED_UNITS) return wireCells((a, b) => text.slice(a, b), data, f, cache);
  if (Buffer.byteLength(text) === text.length) {
    const ascii = Buffer.from(text, 'latin1');
    return wireCells((a, b) => ascii.toString('latin1', a, b), data, f, cache);
  }
  const bytes = Buffer.from(text, 'utf16le');
  return wireCells((a, b) => bytes.toString('utf16le', 2 * a, 2 * b), data, f, cache);
}
const readCell = (get: () => RDF.Term) => get();
const ownCell = (term: RDF.Term) => term;
function unknownTerm(): never {
  throw new InvalidInputError('Unknown continued term');
}

/**
 * Cuts ranges out of a batch's text for terms that outlive it. A call into the runtime
 * per term would cost more than the term, so a range is a slice of a copied piece of at
 * most `PINNED_UNITS`, which is all the text that a kept term keeps alive besides its
 * own. A longer range is copied alone.
 */
function detachedText(text: string): (a: number, b: number) => string {
  if (text.length <= PINNED_UNITS) return (a, b) => text.slice(a, b);
  const ascii = Buffer.byteLength(text) === text.length;
  const bytes = Buffer.from(text, ascii ? 'latin1' : 'utf16le');
  const copy = ascii
    ? (a: number, b: number) => bytes.toString('latin1', a, b)
    : (a: number, b: number) => bytes.toString('utf16le', 2 * a, 2 * b);
  let piece = '';
  let start = 0;
  let end = 0;
  return (a, b) => {
    if (b - a > PINNED_UNITS) return copy(a, b);
    if (a < start || b > end) {
      start = a;
      end = Math.min(a + PINNED_UNITS, text.length);
      piece = copy(start, end);
    }
    return piece.slice(a - start, b - start);
  };
}

function decodeQuads({ text, data }: NativeBatch, f?: RDF.DataFactory): RDF.Quad[] {
  const entries = data[0];
  const rows = data[1];
  const make = f ?? factory;
  const out: RDF.Quad[] = new Array(rows);
  let decode: (id: number) => RDF.Term;
  if (f) {
    const cellAt = detachedCells(text, data, f);
    decode = (id) => cellAt(id)();
  } else {
    const terms: RDF.Term[] = new Array(entries);
    addWireTerms(detachedText(text), data, terms);
    decode = (id) => terms[id] ?? unknownTerm();
  }
  for (let r = 0, cell = 4 + 4 * entries; r < rows; r++, cell += 4)
    out[r] = make.quad(
      decode(data[cell]) as RDF.Quad_Subject,
      decode(data[cell + 1]) as RDF.Quad_Predicate,
      decode(data[cell + 2]) as RDF.Quad_Object,
      decode(data[cell + 3]) as RDF.Quad_Graph,
    );
  return out;
}

/** The quads of a match that are all decoded already; none once the dataset closes. */
function readyQuads(quads: RDF.Quad[], closed: () => boolean) {
  return {
    [Symbol.asyncIterator](): AsyncIterator<RDF.Quad> {
      let i = 0;
      return {
        next: () =>
          Promise.resolve(
            i < quads.length && !closed()
              ? { done: false, value: quads[i++] }
              : ({ done: true, value: undefined } as IteratorResult<RDF.Quad>),
          ),
        return: () => {
          i = quads.length;
          return Promise.resolve({ done: true, value: undefined });
        },
      };
    },
    async toArray() {
      return quads.slice();
    },
    toStream() {
      return Readable.from(this);
    },
  };
}

/**
 * The quads of a match. Each iteration reads the one result, and a result that is ready
 * hands its items out without waiting for a promise first.
 */
function deferredQuads(source: QuadsResult | Promise<QuadsResult>) {
  return {
    [Symbol.asyncIterator](): AsyncIterator<RDF.Quad> {
      let it: AsyncIterator<RDF.Quad> | undefined =
        source instanceof Promise ? undefined : source[Symbol.asyncIterator]();
      const ready = async () => (it ??= (await source)[Symbol.asyncIterator]());
      return {
        next: () => (it ? it.next() : ready().then((i) => i.next())),
        return: async () => {
          await (await source).close();
          return { done: true, value: undefined };
        },
      };
    },
    async toArray() {
      return (await source).toArray();
    },
    toStream() {
      return Readable.from(this);
    },
  };
}

export class Transaction extends Queryable {
  private ended = false;
  private ending?: Promise<unknown>;
  private tokens = new Set<any>();
  private requests: Promise<unknown> = Promise.resolve();
  /** requests queued in `requests` and not settled, which a write must not overtake */
  private inflight = 0;
  private producer?: symbol;

  private timer?: ReturnType<typeof setTimeout>;
  private longWarningTimer?: ReturnType<typeof setTimeout>;
  private readonly inputs = new AbortController();
  private results = new Set<{ close(): Promise<void> }>();
  private interrupt!: (reason: unknown) => void;
  readonly interrupted: Promise<never>;
  private abortListener: () => void;
  constructor(
    private ds: Dataset,
    private handle: NativeTransaction,
    private options: UpdateOptions,
    private release: () => void,
    private readonly family = ds.id,
  ) {
    // A transaction reads its private view eagerly, without a reader permit.
    const { execution, allowMaterialization, noWait, at, ...defaultsForTx } =
      ds.options.queryDefaults ?? {};
    super(defaultsForTx);
    this.interrupted = new Promise((_, reject) => {
      this.interrupt = reject;
    });
    void this.interrupted.catch(() => {});
    this.abortListener = () => this.cancel(options.signal?.reason);
    options.signal?.addEventListener('abort', this.abortListener, { once: true });
    if (options.signal?.aborted) this.abortListener();
    if (options.timeout !== undefined)
      this.timer = setTimeout(() => this.cancel(new QueryTimeoutError()), options.timeout);
    const warnMs = defaults.longTransactionWarningMs;
    if (warnMs > 0) {
      this.longWarningTimer = setTimeout(() => {
        if (!this.ended) {
          process.emitWarning(
            `Sparkles write transaction has been open for more than ${warnMs} ms; a missing await or commit/rollback blocks other writers.`,
            { code: 'SPARKLES_LONG_TRANSACTION', type: 'SparklesWarning' },
          );
        }
      }, warnMs);
      this.longWarningTimer.unref?.();
    }
  }
  private cancel(reason: unknown) {
    for (const token of this.tokens) token.cancel();
    this.interrupt(reason);
    void this.rollback().catch(() => {});
  }
  private checkProducer() {
    if (this.producer && transactionContext.getStore()?.has(this.producer))
      throw new ConflictError('A bulk input producer cannot wait on its own transaction');
  }
  private async call<T>(
    options: OperationOptions,
    f: (cancel: NativeCancellation) => T | Promise<T>,
  ): Promise<T> {
    this.checkProducer();
    if (this.ended) throw new InvalidInputError('Transaction has ended');
    options.signal?.throwIfAborted();
    // only an operation that takes the token gets one; a write such as `add` does not
    const token = f.length >= 1 ? new native.Cancellation() : undefined;
    if (token) this.tokens.add(token);
    const abort = () => token?.cancel();
    options.signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      options.timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, options.timeout);
    const request = this.requests.then(async () => {
      if (this.ended) throw new InvalidInputError('Transaction has ended');
      return f(token!);
    });
    this.requests = request.catch(() => {});
    this.inflight++;
    try {
      const value = await request;
      if (options.signal?.aborted) throw options.signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      return value;
    } catch (e) {
      if (options.signal?.aborted) throw options.signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      this.inflight--;
      if (timer) clearTimeout(timer);
      options.signal?.removeEventListener('abort', abort);
      if (token) this.tokens.delete(token);
    }
  }
  /**
   * Insert or remove quads. When no earlier request is pending, the quads go to the addon
   * at once, which on a dataset in memory usually applies them before it returns, so
   * a single add costs no promise round trip through the queue.
   */
  private write(insert: boolean, quads: readonly RDF.Quad[]): Promise<number> {
    if (this.inflight > 0) return this.call({}, () => this.writeNow(insert, quads));
    if (this.ended) return Promise.reject(new InvalidInputError('Transaction has ended'));
    let r: number | Promise<number>;
    try {
      r = this.writeNow(insert, quads);
    } catch (e) {
      return Promise.reject(nativeError(e));
    }
    if (typeof r === 'number') return Promise.resolve(r);
    // the transaction's thread answers later: later requests queue behind this one
    return this.call({}, () => r);
  }
  /**
   * Insert or remove one quad, as `write` does. A write that the addon applies before it
   * returns answers with a promise that is already settled.
   */
  private writeOne(insert: boolean, quad: RDF.Quad): Promise<boolean> {
    if (this.inflight > 0 || this.ended) return this.write(insert, [quad]).then((n) => n > 0);
    let r: number | Promise<number>;
    try {
      r = this.writeNow(insert, quad);
    } catch (e) {
      return Promise.reject(nativeError(e));
    }
    if (typeof r === 'number') return r > 0 ? settledTrue : settledFalse;
    return this.call({}, () => r).then((n) => n > 0);
  }
  private writeNow(insert: boolean, quads: readonly RDF.Quad[] | RDF.Quad) {
    const terms = this.ds.terms;
    const { text, data } = Array.isArray(quads)
      ? terms.encode(quads)
      : terms.encodeQuad(quads as RDF.Quad);
    try {
      if (text === null)
        return this.handle.writeHandles(insert, data[0], data[1], data[2], data[3]);
      return this.handle.write(insert, text, data);
    } catch (e) {
      terms.forget();
      throw e;
    }
  }
  protected override result(
    handle: NativeResult,
    options: QueryOptions,
    info: any = resultInfo(handle),
  ): QueryResult {
    if (info.type === 'boolean') {
      void handle.close();
      return { type: 'boolean', value: info.value, plan: info.plan, timing: info.timing };
    }
    const result: PullResult<unknown> = new PullResult(
      handle,
      options,
      () => {
        this.results.delete(result);
      },
      info,
    );
    this.results.add(result);
    return result as unknown as BindingsResult | QuadsResult;
  }
  protected read(text: string, options: QueryOptions) {
    if (options.allowMaterialization === false || options.noWait !== undefined)
      throw new UnsupportedError(
        'Transaction queries require eager execution and do not acquire a reader permit',
      );
    return this.call(options, (cancel) =>
      this.handle.query(text, queryWireOptions(options, cancel), cancel),
    );
  }
  async update(text: string, options: UpdateOptions = {}) {
    supportedOptions('Transaction update', options, [
      'signal',
      'timeout',
      'baseIri',
      'prefixes',
      'aggregateErrors',
      'dryRun',
      'ifHead',
    ]);
    if (options.dryRun)
      throw new UnsupportedError('Transaction dryRun is unsupported; use dataset update dryRun');
    if (options.ifHead !== undefined)
      throw new UnsupportedError(
        'Transaction update ifHead is unsupported; set it when beginning the transaction',
      );
    return updateResult(
      await this.call<string>(options, (cancel) =>
        this.handle.update(text, wireOptions(options), cancel),
      ),
    );
  }
  /** Algorithm statistics including this transaction's uncommitted writes. */
  async algorithmStats(
    request: Configuration,
    options: Pick<
      QueryOptions,
      'signal' | 'timeout' | 'includeInferred' | 'inference' | 'maxMemoryBytes'
    > = {},
  ): Promise<Configuration> {
    supportedOptions('Transaction algorithmStats', options, [
      'signal',
      'timeout',
      'includeInferred',
      'inference',
      'maxMemoryBytes',
    ]);
    const text = await this.call(options, (cancel) =>
      this.handle.algorithmStats(JSON.stringify(request), wireOptions(options), cancel),
    );
    return adminResult(JSON.parse(text)) as Configuration;
  }
  async addBatch(quads: RDF.Quad[]) {
    return this.addAll(quads);
  }
  private writeAll(insert: boolean, quads: QuadInput) {
    // Reserve the request before the first yield so a later write cannot pass it.
    const limits = this.batchLimits();
    return this.call({}, async () => {
      const producer = (this.producer = Symbol());
      // A manually opened transaction has no callback context to guard its writer.
      const context = new Set(transactionContext.getStore()).add(this.family).add(producer);
      let applied = false;
      try {
        return await transactionContext.run(context, async () => {
          let changed = 0n;
          for await (const batch of quadBatches(quads, limits, this.inputs.signal)) {
            this.inputs.signal.throwIfAborted();
            changed += BigInt(await this.writeNow(insert, batch));
            applied = true;
          }
          return changed;
        });
      } catch (e) {
        // A JS iterator or encoder failure never reaches the native poison flag.
        // Abort before settling this request, including for a queued commit.
        if (applied) await this.rollback();
        throw e;
      } finally {
        this.producer = undefined;
      }
    });
  }
  addAll(quads: QuadInput) {
    return this.writeAll(true, quads);
  }
  deleteAll(quads: QuadInput) {
    return this.writeAll(false, quads);
  }
  /**
   * Remove every quad that a match of the pattern gives, in one request; the number
   * removed. Missing terms match any, and blank nodes name the nodes that `match` gives,
   * as for `match`. Ending the transaction, by an abort or a timeout, stops the removal.
   */
  async removeMatching(
    s?: RDF.Term | null,
    p?: RDF.Term | null,
    o?: RDF.Term | null,
    g?: RDF.Term | null,
  ): Promise<bigint> {
    const removed = await this.call<string>({}, (cancel) => {
      const terms = this.ds.terms;
      const { text, data } = terms.pattern(s, p, o, g);
      try {
        return this.handle.removeMatching(text, data, cancel);
      } catch (e) {
        terms.forget();
        throw e;
      }
    });
    return BigInt(removed);
  }
  add(quad: RDF.Quad): Promise<boolean> {
    return this.writeOne(true, quad);
  }
  delete(quad: RDF.Quad): Promise<boolean> {
    return this.writeOne(false, quad);
  }
  match(s?: RDF.Term | null, p?: RDF.Term | null, o?: RDF.Term | null, g?: RDF.Term | null) {
    const limits = this.batchLimits();
    return deferredQuads(
      this.call<NativeResult>({}, () => {
        const terms = this.ds.terms;
        const { text, data } = terms.pattern(s, p, o, g);
        try {
          return this.handle.matchedRequest(text, data, limits.batchSize, limits.batchBytes);
        } catch (e) {
          terms.forget();
          throw e;
        }
      }).then((handle) => this.result(handle, limits, scanInfo) as QuadsResult),
    );
  }
  async commit(): Promise<CommitReceipt> {
    this.checkProducer();
    await this.requests;
    if (this.ended) throw new InvalidInputError('Transaction has ended');
    return receiptOf(JSON.parse((await this.end(true)) as string))!;
  }
  async rollback() {
    for (const token of this.tokens) token.cancel();
    if (this.ending) {
      await this.ending;
      return;
    }
    if (!this.ended) await this.end(false);
  }
  private end(commit: boolean) {
    this.ended = true;
    this.inputs.abort(new InvalidInputError('Transaction has ended'));
    if (this.timer) clearTimeout(this.timer);
    if (this.longWarningTimer) clearTimeout(this.longWarningTimer);
    this.options.signal?.removeEventListener('abort', this.abortListener);
    return (this.ending = Promise.allSettled([...this.results].map((result) => result.close()))
      .then(() => this.handle.end(commit))
      .catch((e: unknown) => {
        throw nativeError(e);
      })
      .finally(this.release));
  }
  async [Symbol.asyncDispose]() {
    await this.rollback();
  }
}

export interface CatalogDatasetInfo {
  name: string;
  id: string;
  kind: 'persistent' | 'mem';
  path: string | null;
  attached: boolean;
  reservedBy: string | null;
}
/** A name claim; close releases it, including when its catalog closes. */
export class CatalogReservation {
  private closed = false;
  /** @internal */ constructor(
    private handle: NativeReservationHandle,
    public readonly name: string,
    private release: () => void,
  ) {}
  close() {
    if (!this.closed) {
      this.closed = true;
      this.handle.close();
      this.release();
    }
  }
  async [Symbol.asyncDispose]() {
    this.close();
  }
}
export class Catalog {
  private closed = false;
  private tokens = new Set<any>();
  private repositoriesOwned = new Set<Repository>();
  private reservations = new Set<CatalogReservation>();
  private datasets = new Set<Dataset>();
  private operations = new Set<Promise<unknown>>();
  private closePromise?: Promise<void>;
  private constructor(
    private handle: NativeCatalog,
    public readonly path: string | null,
    private options: DatasetOptions,
  ) {
    this.options = { ...options, queryDefaults: snapshotDefaults(options.queryDefaults) };
  }
  static memory(options: DatasetOptions = {}) {
    return new Catalog(native.NativeCatalog.memory(datasetWire(options)), null, options);
  }
  static async open(path: string, options: DatasetOptions = {}) {
    options = { ...options, queryDefaults: snapshotDefaults(options.queryDefaults) };
    try {
      return new Catalog(
        await native.NativeCatalog.open(path, datasetWire(options)),
        path,
        options,
      );
    } catch (e) {
      throw nativeError(e);
    }
  }
  private check() {
    if (this.closed) throw new InvalidInputError('Catalog is closed');
  }
  private dataset(op: string, args: Configuration) {
    this.check();
    const task = (async () => {
      try {
        const handle = await this.handle.dataset(op, JSON.stringify(args));
        if (!handle) return null;
        if (this.closed) {
          handle.close();
          throw new InvalidInputError('Catalog is closed');
        }
        const ds = Dataset.fromNative(handle, null, this.options);
        this.datasets.add(ds);
        return ds;
      } catch (e) {
        throw nativeError(e);
      }
    })();
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private track<T>(task: Promise<T>) {
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private admin<T>(op: string, args: Configuration = {}): Promise<T> {
    this.check();
    return this.track(
      (async () => {
        try {
          return JSON.parse(await this.handle.admin(op, JSON.stringify(args)));
        } catch (e) {
          throw nativeError(e);
        }
      })(),
    );
  }
  list() {
    return this.admin<CatalogDatasetInfo[]>('list');
  }
  /** Collect legacy catalog backup-file paths without reading their contents. */
  backupFiles() {
    return this.admin<{ name: string; path: string }[]>('backupFiles');
  }
  reserve(name: string, kind: 'clone' | 'restore', holder: string): Promise<CatalogReservation> {
    this.check();
    return this.track(
      (async () => {
        let handle: NativeReservationHandle;
        try {
          handle = await this.handle.reserve(name, kind, holder);
        } catch (e) {
          throw nativeError(e);
        }
        if (this.closed) {
          handle.close();
          throw new InvalidInputError('Catalog is closed');
        }
        const reservation = new CatalogReservation(handle, name, () =>
          this.reservations.delete(reservation),
        );
        this.reservations.add(reservation);
        return reservation;
      })(),
    );
  }
  /** Offline retention is a blocking repository operation; dryRun defaults true. */
  applyRetention(
    policy: BackupPolicy,
    options: { dryRun?: boolean } = {},
  ): Promise<RetentionReport> {
    this.check();
    for (const key of Object.keys(options))
      if (key !== 'dryRun') throw new UnsupportedError(`Retention does not support ${key}`);
    return this.track(
      (async () => {
        try {
          return policyResult(
            JSON.parse(
              await this.handle.applyRetention(JSON.stringify(policy), options.dryRun ?? true),
            ),
          );
        } catch (e) {
          throw nativeError(e);
        }
      })(),
    );
  }
  /** Execute one manual policy run with cancellation and writer admission. */
  async runPolicy(policy: BackupPolicy, options: OperationOptions = {}): Promise<PolicyRun> {
    this.check();
    for (const key of Object.keys(options))
      if (key !== 'signal' && key !== 'timeout')
        throw new UnsupportedError(`Policy runs do not support ${key}`);
    options.signal?.throwIfAborted();
    wireOptions(options);
    const started = Date.now();
    // Reject same-family transaction owners before capture waits on its writer.
    for (const info of await this.list())
      if (
        (policy.datasets ?? ['*']).some((p) =>
          new RegExp(
            '^' +
              p
                .split('*')
                .map((s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
                .join('.*') +
              '$',
          ).test(info.name),
        )
      )
        await this.checkFamily(info.name);
    this.check();
    options.signal?.throwIfAborted();
    const remaining =
      options.timeout === undefined ? undefined : options.timeout - (Date.now() - started);
    if (remaining !== undefined && remaining <= 0) throw new QueryTimeoutError();
    const wire = wireOptions({ ...options, timeout: remaining });
    const token = new native.Cancellation();
    this.tokens.add(token);
    let timedOut = false;
    const abort = () => token.cancel();
    options.signal?.addEventListener('abort', abort, { once: true });
    const timer =
      remaining === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, remaining);
    const progress = makeProgress(options.onProgress);
    return this.track(
      (async () => {
        try {
          return policyResult(
            JSON.parse(
              await this.handle.runPolicy(JSON.stringify(policy), wire, token, progress.callback),
            ),
          );
        } catch (e) {
          if (options.signal?.aborted) throw options.signal.reason;
          if (timedOut) throw new QueryTimeoutError();
          throw nativeError(e);
        } finally {
          progress.stop();
          this.tokens.delete(token);
          if (timer) clearTimeout(timer);
          options.signal?.removeEventListener('abort', abort);
        }
      })(),
    );
  }
  info(name: string) {
    return this.admin<CatalogDatasetInfo | null>('info', { name });
  }
  get(name: string) {
    return this.dataset('get', { name });
  }
  getById(id: string) {
    return this.dataset('getById', { name: id });
  }
  static async inspect(path: string): Promise<CatalogDatasetInfo[]> {
    try {
      return JSON.parse(await native.NativeCatalog.inspect(path));
    } catch (e) {
      throw nativeError(e);
    }
  }
  async create(name: string, options: { kind?: 'persistent' | 'mem' } = {}) {
    return (await this.dataset('create', { name, ...options }))!;
  }
  async attach(name: string, path?: string) {
    return (await this.dataset('attach', { name, path }))!;
  }
  private async checkFamily(name: string) {
    const ds = await this.get(name);
    try {
      ds?.check(true);
    } finally {
      await ds?.close();
    }
  }
  async rename(name: string, to: string) {
    await this.checkFamily(name);
    return (await this.dataset('rename', { name, to }))!;
  }
  async delete(name: string) {
    await this.checkFamily(name);
    return this.admin<boolean>('delete', { name });
  }
  /**
   * Copy a dataset of the catalog under a new name. `jobs: true` also copies its job records
   * under new ids with their unfinished work paused, and `clonedJobs` of the clone counts
   * them.
   */
  async clone(source: string, name: string, options: OperationOptions & { jobs?: boolean } = {}) {
    const jobs = cloneJobs('Catalog clone', options);
    supportedOptions('Catalog clone', options, ['signal', 'timeout', 'onProgress', 'jobs']);
    // The caller may change its object while the source is looked up.
    const { signal, timeout, onProgress } = options;
    const captured: OperationOptions & { jobs: boolean } = { timeout, jobs };
    const wire = wireOptions(captured);
    await this.checkFamily(source);
    this.check();
    signal?.throwIfAborted();
    const token = new native.Cancellation();
    this.tokens.add(token);
    let timedOut = false;
    const abort = () => token.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, timeout);
    const progress = makeProgress(onProgress);
    return this.track(
      (async () => {
        try {
          const handle = await this.handle.cloneDataset(
            source,
            name,
            wire,
            token,
            progress.callback,
          );
          if (this.closed || signal?.aborted || timedOut) {
            await handle.close();
            signal?.throwIfAborted();
            if (timedOut) throw new QueryTimeoutError();
            throw new InvalidInputError('Catalog is closed');
          }
          const ds = Dataset.fromNative(handle, null, this.options);
          this.datasets.add(ds);
          return ds;
        } catch (e) {
          if (signal?.aborted) throw signal.reason;
          if (timedOut) throw new QueryTimeoutError();
          throw nativeError(e);
        } finally {
          progress.stop();
          this.tokens.delete(token);
          if (timer) clearTimeout(timer);
          signal?.removeEventListener('abort', abort);
        }
      })(),
    );
  }
  get repositories() {
    const cat = this;
    return {
      list: () => cat.admin<Configuration[]>('repositories.list'),
      get: (name: string) => cat.admin<Configuration>('repositories.get', { name }),
      add: (config: Configuration) => cat.admin<Configuration>('repositories.add', { config }),
      update: (name: string, config: Configuration) =>
        cat.admin<Configuration>('repositories.update', { name, config }),
      remove: (name: string) => cat.admin<boolean>('repositories.remove', { name }),
      /** Add immutable operator-defined entries to this catalog's shared registry. */
      withFixed: (entries: Configuration[]) =>
        cat.admin<Configuration[]>('repositories.withFixed', { entries }),
      async open(name: string) {
        cat.check();
        return cat.track(
          (async () => {
            try {
              const repo = Repository.fromNative(await cat.handle.repository(name));
              if (cat.closed) {
                await repo.close();
                throw new InvalidInputError('Catalog is closed');
              }
              cat.repositoriesOwned.add(repo);
              return repo;
            } catch (e) {
              throw nativeError(e);
            }
          })(),
        );
      },
    };
  }
  restore(repository: Repository, name: string, target: string, options: UpdateOptions = {}) {
    this.check();
    return this.track(this.restoreInner(repository, name, target, options));
  }
  private async restoreInner(
    repository: Repository,
    name: string,
    target: string,
    options: UpdateOptions,
  ) {
    if (options.dryRun || options.ifHead !== undefined)
      throw new UnsupportedError('Restore does not support dryRun or ifHead');
    this.check();
    options.signal?.throwIfAborted();
    const cancel = new native.Cancellation();
    this.tokens.add(cancel);
    let timedOut = false;
    const abort = () => cancel.cancel();
    options.signal?.addEventListener('abort', abort, { once: true });
    const timer =
      options.timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, options.timeout);
    const progress = makeProgress(options.onProgress);
    try {
      const handle = await this.handle.restore(
        repository.nativeHandle(),
        name,
        target,
        wireOptions(options),
        cancel,
        progress.callback,
      );
      if (this.closed || options.signal?.aborted || timedOut) {
        await handle.close();
        options.signal?.throwIfAborted();
        if (timedOut) throw new QueryTimeoutError();
        throw new InvalidInputError('Catalog is closed');
      }
      const ds = Dataset.fromNative(handle, null, this.options);
      this.datasets.add(ds);
      return ds;
    } catch (e) {
      if (options.signal?.aborted) throw options.signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      progress.stop();
      this.tokens.delete(cancel);
      if (timer) clearTimeout(timer);
      options.signal?.removeEventListener('abort', abort);
    }
  }
  close() {
    return (this.closePromise ??= (async () => {
      this.closed = true;
      for (const reservation of this.reservations) reservation.close();
      this.reservations.clear();
      for (const token of this.tokens) token.cancel();
      await Promise.allSettled([...this.datasets].map((ds) => ds.close()));
      await Promise.allSettled([...this.operations]);
      await Promise.allSettled([...this.repositoriesOwned].map((repo) => repo.close()));
      this.repositoriesOwned.clear();
      await Promise.allSettled([...this.datasets].map((ds) => ds.close()));
      this.datasets.clear();
      this.handle.close();
    })());
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}

export class Repository {
  private closed = false;
  private operations = new Set<Promise<unknown>>();
  private tokens = new Set<any>();
  private closePromise?: Promise<void>;
  private constructor(private handle: NativeRepository) {}
  /** @internal */ static fromNative(handle: NativeRepository) {
    return new Repository(handle);
  }
  static async open(config: Configuration, options: { init?: boolean } = {}) {
    try {
      return new Repository(
        await native.NativeRepository.open(JSON.stringify(config), options.init ?? true),
      );
    } catch (e) {
      throw nativeError(e);
    }
  }
  /** @internal */ nativeHandle() {
    if (this.closed) throw new InvalidInputError('Repository is closed');
    return this.handle;
  }
  private call<T>(
    op: string,
    args: Configuration = {},
    options: OperationOptions = {},
  ): Promise<T> {
    const task = this.callInner<T>(op, args, options);
    this.operations.add(task);
    void task.finally(() => this.operations.delete(task)).catch(() => {});
    return task;
  }
  private async callInner<T>(
    op: string,
    args: Configuration = {},
    options: OperationOptions = {},
  ): Promise<T> {
    const handle = this.nativeHandle();
    options.signal?.throwIfAborted();
    const token = new native.Cancellation();
    this.tokens.add(token);
    const abort = () => token.cancel();
    options.signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      options.timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, options.timeout);
    try {
      const value = await handle.admin(op, JSON.stringify(args), token);
      options.signal?.throwIfAborted();
      if (timedOut) throw new QueryTimeoutError();
      if (this.closed) throw new InvalidInputError('Repository is closed');
      return adminResult(JSON.parse(value));
    } catch (e) {
      if (options.signal?.aborted) throw options.signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      this.tokens.delete(token);
      if (timer) clearTimeout(timer);
      options.signal?.removeEventListener('abort', abort);
    }
  }
  list(options: OperationOptions & { dataset?: string; before?: string; limit?: number } = {}) {
    return this.call<Configuration[]>('list', { ...options }, options);
  }
  stats(o?: OperationOptions) {
    return this.call<Configuration>('stats', {}, o);
  }
  test(o?: OperationOptions) {
    return this.call<Configuration>('test', {}, o);
  }
  verify(names: string[], o?: OperationOptions) {
    return this.call<Configuration>('verify', { names }, o);
  }
  gc(options: OperationOptions & { dryRun?: boolean } = {}) {
    return this.call<Configuration>('gc', { ...options }, options);
  }
  locks(o?: OperationOptions) {
    return this.call<Configuration[]>('locks', {}, o);
  }
  breakLock(id: string, o?: OperationOptions) {
    return this.call<boolean>('breakLock', { id }, o);
  }
  restoreToDir(name: string, path: string, o?: OperationOptions) {
    return this.call<Configuration>('restoreToDir', { name, path }, o);
  }
  close() {
    return (this.closePromise ??= (async () => {
      this.closed = true;
      for (const token of this.tokens) token.cancel();
      await Promise.allSettled([...this.operations]);
      this.handle.close();
    })());
  }
  async [Symbol.asyncDispose]() {
    await this.close();
  }
}

export { parse, serialize, type ParseOptions, type SerializeOptions } from './rdf.js';
