import { AsyncLocalStorage } from 'node:async_hooks';
import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  factory,
  encodeTerm,
  decodeTerm,
  resolveQueryOptions,
  supportedOptions,
  updateKeys,
  type DescribeCallback,
  type QueryDefaults,
  nativeError,
  InvalidInputError,
  UnsupportedError,
  QueryTimeoutError,
  receiptOf,
  unsigned,
  type OperationOptions,
  type ProgressEvent,
  type QueryOptions,
  type UpdateOptions,
  type UpdateResult,
} from '@sparkles-rdf/common';
import {
  native,
  type NativeCancellation,
  type NativeDataset,
  type NativeProgressCallback,
} from './native.js';
import { TermCache } from './terms.js';

export const transactionContext = new AsyncLocalStorage<ReadonlySet<string | symbol>>();
/** The term numbering of each native dataset, which every wrapper of it must share. */
const termCaches = new WeakMap<NativeDataset, TermCache>();
export function termsOf(handle: NativeDataset) {
  let terms = termCaches.get(handle);
  if (!terms) termCaches.set(handle, (terms = new TermCache()));
  return terms;
}
export const defaults = { batchSize: 8192, batchBytes: 1 << 20, longTransactionWarningMs: 30_000 };
/** rows of a match's first batch when it is computed on the JavaScript thread */
export const INLINE_ROWS = 16;
/** the information of a quad scan, which `info()` would only repeat */
export const scanInfo = { type: 'quads' };
/**
 * The settled answers of a call that finished on this thread, such as `has()` on a
 * dataset in memory. Handing out one settled promise saves making one per call.
 */
export const settledTrue = Promise.resolve(true);
export const settledFalse = Promise.resolve(false);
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
export function datasetWire({ queryDefaults: _defaults, ...options }: DatasetOptions) {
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
export function checkLoadOptions(options: LoadOptions) {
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
export function byteLimit(maxBytes: number | undefined) {
  if (maxBytes !== undefined && (!Number.isSafeInteger(maxBytes) || maxBytes < 0))
    throw new InvalidInputError('maxBytes must be a non-negative safe integer');
  return maxBytes;
}
export function chunkLimit(chunkBytes: number | undefined) {
  if (
    chunkBytes !== undefined &&
    (!Number.isInteger(chunkBytes) || chunkBytes < 1024 || chunkBytes > 4 * 1024 * 1024)
  )
    throw new InvalidInputError('chunkBytes must be an integer from 1024 to 4194304');
  return chunkBytes;
}
export function dumpOptions(options: DumpOptions, textOnly = false) {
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
export function makeProgress(onProgress?: (event: ProgressEvent) => void): {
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
export const DESCRIBE_TEXT = 1024 * 1024;
/** A name for an error message, which user code chooses and so is cut short. */
export const shortName = (name: unknown) =>
  typeof name === 'string' && name ? name.slice(0, 100) : 'a value';
/**
 * A DESCRIBE callback as the native module calls it (see `NativeCancellation.describe`). It
 * never throws, and an error's text stays here, since it may hold the caller's data.
 */
export function nativeDescribe(callback: DescribeCallback) {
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
export const describeCallback = (options: QueryOptions | UpdateOptions) => {
  const describe = 'describe' in options ? options.describe : undefined;
  if (typeof describe === 'function') return describe;
  return typeof describe === 'object' ? describe?.handler : undefined;
};
/** The `jobs` option of a clone, which copies the job records only for `true`. */
export function cloneJobs(operation: string, options: { jobs?: unknown }): boolean {
  if (!options || Object.prototype.toString.call(options) !== '[object Object]')
    throw new InvalidInputError(`${operation} options must be an object`);
  const { jobs } = options;
  if (jobs !== undefined && typeof jobs !== 'boolean')
    throw new InvalidInputError('jobs must be a boolean');
  return jobs === true;
}
/** `cancel` is the token of the query that the options are for, which owns its callback. */
export function wireOptions(
  options: QueryOptions | UpdateOptions = {},
  cancel?: NativeCancellation,
) {
  return JSON.stringify(wireObject(options, cancel));
}
export function wireObject(options: QueryOptions | UpdateOptions, cancel?: NativeCancellation) {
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
/** Options that calls read by name, so an object may also inherit them or hide them from a copy. */
const NAMED = [
  ...['signal', 'timeout', 'onProgress', 'noWait', 'ifHead', 'at', 'dryRun', 'message'],
  ...['after', 'batch', 'factory'],
];
/**
 * A copy of the options that a call reads again after it has returned, since the caller may
 * change its object meanwhile. The arrays, records and dates that options hold are copied too.
 */
export function capture<T extends object>(options: T): T {
  if (Object.prototype.toString.call(options) !== '[object Object]') return options;
  const copy = (key: string, value: unknown) => {
    // a data factory is an object to call, whatever its prototype
    if (key === 'factory') return value;
    if (Array.isArray(value)) return [...value];
    if (value instanceof Date) return new Date(value);
    if (typeof value !== 'object' || value === null) return value;
    const prototype = Object.getPrototypeOf(value);
    return prototype === Object.prototype || prototype === null ? { ...value } : value;
  };
  const captured = Object.fromEntries(Object.entries(options).map(([k, v]) => [k, copy(k, v)]));
  for (const key of NAMED) {
    if (key in captured) continue;
    const value = (options as Record<string, unknown>)[key];
    if (value !== undefined) captured[key] = copy(key, value);
  }
  return captured as T;
}
export function updateResult(text: string): UpdateResult {
  const v = JSON.parse(text);
  return {
    ...v,
    inserted: BigInt(v.inserted),
    deleted: BigInt(v.deleted),
    receipt: receiptOf(v.receipt),
  };
}
/** A query's wire options, asking for the first batch to come with the result. */
export function queryWireOptions(options: QueryOptions, cancel: NativeCancellation) {
  const object = wireObject(options, cancel);
  object.continueTerms = !options.factory;
  object.firstBatch = [
    options.batchSize ?? defaults.batchSize,
    options.batchBytes ?? defaults.batchBytes,
  ];
  return JSON.stringify(object);
}
export const pattern = (
  s?: RDF.Term | null,
  p?: RDF.Term | null,
  o?: RDF.Term | null,
  g?: RDF.Term | null,
) => JSON.stringify([s, p, o, g].map((v) => (v == null ? null : encodeTerm(v))));
