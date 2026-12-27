import { adminOptions } from './admin-options.js';
import { EventEmitter } from 'node:events';
import { Readable } from 'node:stream';
import { types as utilTypes } from 'node:util';
import { setImmediate as yieldTurn } from 'node:timers/promises';
import type * as RDF from '@rdfjs/types';
import {
  factory,
  encodeTerm,
  decodeTerm,
  addWireTerms,
  ownOptions,
  queryKeys,
  resolveQueryOptions,
  snapshotDefaults,
  supportedOptions,
  updateKeys,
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
  type QueryDefaults,
  type QueryAdministration,
  type OperationOptions,
  type QueryOptions,
  type UpdateOptions,
  type UpdateResult,
  type CommitReceipt,
  type QueryResult,
  type BindingsResult,
  type QuadsResult,
} from '@sparkles-rdf/common';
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
import { policyResult, type BackupPolicy, type PolicyRun, type RetentionReport } from './policy.js';
import {
  native,
  type NativeBatch,
  type NativeByteStream,
  type NativeCancellation,
  type NativeDataset,
  type NativePreparedQuery,
  type NativeResult,
  type NativeTransaction,
} from './native.js';
import { TermCache, quadBatches, streamQuads, type QuadInput } from './terms.js';
import { inputBytes, inputIterator, type RdfInput } from './rdf.js';
import {
  transactionContext,
  termsOf,
  defaults,
  INLINE_ROWS,
  scanInfo,
  settledTrue,
  settledFalse,
  datasetWire,
  checkLoadOptions,
  byteLimit,
  chunkLimit,
  dumpOptions,
  makeProgress,
  describeCallback,
  cloneJobs,
  capture,
  wireOptions,
  wireObject,
  updateResult,
  queryWireOptions,
  pattern,
  type DatasetOptions,
  type LoadOptions,
  type DumpOptions,
  type ByteStreamOptions,
} from './options.js';
import {
  PullResult,
  resultInfo,
  ownBytes,
  decodeQuads,
  readyQuads,
  deferredQuads,
  ABORTED,
  WORKER_ENDED,
  type Interrupt,
} from './results.js';
import { Queryable } from './queryable.js';
import { PreparedQuery, type PrepareOptions } from './prepared.js';
import { Transaction } from './transaction.js';
import { Repository } from './repository.js';

/**
 * The options of a write that commits before the addon answers, so an abort, a timeout or a
 * close that comes with the answer must not report it as failed.
 */
const published = ({
  signal,
  timeout,
}: OperationOptions): OperationOptions & { publishedWins: true } => ({
  signal,
  timeout,
  publishedWins: true,
});

/** What a load answers from the addon's wire form. */
const loaded = (result: { inserted: string; receipt: any }) => ({
  inserted: BigInt(result.inserted),
  receipt: receiptOf(result.receipt)!,
});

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
      async (name, params, given) => {
        const { version, ...request } = ownOptions(given, [...queryKeys, 'version']);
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
      run: async (request: Configuration, options: QueryOptions = {}) => {
        const read = capture(options, queryKeys);
        return this.query(await admin.queryText(request, false), read);
      },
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
    const keys =
      op === 'algo.stats'
        ? [
            'timeout',
            'signal',
            'onProgress',
            'at',
            'includeInferred',
            'inference',
            'maxMemoryBytes',
          ]
        : op === 'explain' || op === 'graph.groups' || op === 'graphql.execute'
          ? [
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
            ]
          : adminOptions(op, lock);
    // one copy for the checks, the run and the wire, since a getter may change its value
    const refused = op === 'applyPatch' ? ['dryRun'] : ['dryRun', 'ifHead'];
    options = ownOptions(options, [...keys, ...refused]);
    if (options.dryRun)
      throw new UnsupportedError(
        'Administration dryRun is unsupported; use branch previews or update dryRun',
      );
    if (options.ifHead !== undefined && op !== 'applyPatch')
      throw new UnsupportedError('ifHead is unsupported for this administration operation');
    supportedOptions(op, options, keys);
    if (op === 'algo.stats') {
      const { at } = options as QueryOptions;
      if (
        at !== undefined &&
        !['number', 'bigint', 'string'].includes(typeof at) &&
        !(at instanceof Date)
      )
        throw new InvalidInputError('at must be a commit, date or snapshot reference');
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
      signal: options.signal,
      timeout: options.timeout,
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
    const { onProgress, ...read } = ownOptions(options, [...queryKeys, 'onProgress']);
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
    const keys = ['signal', 'timeout', 'onProgress', 'graphs', 'at', 'jobs'];
    options = ownOptions(options, keys);
    supportedOptions('Clone', options, keys);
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
      options: UpdateOptions = {},
    ): Promise<T> => {
      const o = ownOptions(options, [...updateKeys, 'onProgress']);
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
      // The write starts after the caller has the emitter to listen on, and an input that
      // is refused before any request is an `error` event too, not an uncaught exception.
      void Promise.resolve()
        .then(f)
        .then(
          () => events.emit('end'),
          (error) => events.emit('error', error),
        );
      return events;
    };
    const written = (stream: RDF.Stream, write: (quads: QuadInput) => Promise<unknown>) => {
      const { quads, close } = streamQuads(stream);
      // a write that is refused before its first read leaves the stream to this
      return completed(async () => {
        try {
          await write(quads);
        } finally {
          close();
        }
      });
    };
    return {
      ...this.source(),
      import: (stream: RDF.Stream) => written(stream, (quads) => ds.addAll(quads)),
      remove: (stream: RDF.Stream) =>
        written(stream, (quads) => ds.transaction((tx) => tx.deleteAll(quads))),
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
    const { after: start = 0, ...page } = capture(options, [
      'signal',
      'timeout',
      'onProgress',
      'after',
      'maxCommits',
      'maxQuads',
    ]);
    const controller = new AbortController();
    let closed = false;
    let ending: Promise<void> | undefined;
    const signal = page.signal
      ? AbortSignal.any([page.signal, controller.signal])
      : controller.signal;
    const owner = { close: () => close() };
    this.results.add(owner);
    const generator: AsyncGenerator<CommitChanges, void, unknown> = (async function* () {
      let after = BigInt(unsigned(start));
      try {
        while (true) {
          signal.throwIfAborted();
          const changes = await ds.history.changes(after, { ...page, signal });
          for (const commit of changes.commits) {
            if (!commit.complete)
              throw new BudgetExceededError(
                'Commit exceeds the change-feed quad limit; increase maxQuads',
                { commit: commit.commit.seq, after, maxQuads: page.maxQuads ?? 10000 },
              );
            signal.throwIfAborted();
            yield commit;
          }
          after = changes.next;
          if (changes.commits.length === 0)
            await ds.waitForCommit(after, { timeout: page.timeout, signal });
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
    // The caller may change its object before the operation ends.
    const { signal, timeout } = options;
    const { answersWhenStopped, publishedWins } = options as {
      answersWhenStopped?: boolean;
      publishedWins?: boolean;
    };
    signal?.throwIfAborted();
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
    const abort = () => stop(signal?.reason);
    signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            stop(new QueryTimeoutError());
          }, timeout);
    const task = (async () => {
      try {
        const value = await operation(cancel!, controller?.signal as AbortSignal);
        // a partial classification answers with what it proved when the caller's timeout
        // or signal stops it, but not when the dataset closes, and a write that the addon
        // reports done answers with its result, since it has published
        if (stopped && !(stopped.byCaller && answersWhenStopped) && !publishedWins) {
          const handle = value as any;
          if (handle && typeof handle.end === 'function') await handle.end(false);
          else if (handle && typeof handle.close === 'function') await handle.close();
          throw stopped.reason;
        }
        return value;
      } catch (e) {
        if (signal?.aborted) throw signal.reason;
        if (timedOut) throw new QueryTimeoutError();
        throw nativeError(e);
      } finally {
        if (timer) clearTimeout(timer);
        signal?.removeEventListener('abort', abort);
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
    const keys = ['signal', 'timeout', 'baseIri', 'prefixes'];
    options = capture(options, keys);
    supportedOptions('Prepare', options, keys);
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
    if (this.closing) {
      await pq.close();
      throw new InvalidInputError('Dataset is closed');
    }
    return pq;
  }
  protected read(text: string, options: QueryOptions) {
    return this.run(options, (cancel) =>
      this.handle.query(text, queryWireOptions(options, cancel), cancel),
    );
  }
  /** @internal */
  async executePrepared(handle: NativePreparedQuery, options: QueryOptions): Promise<QueryResult> {
    options = this.queryOptions({
      baseIri: undefined,
      prefixes: undefined,
      ...ownOptions(options, queryKeys),
    });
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
    // a dataset that started to close since the answer has already closed its results
    if (this.closing) {
      void handle.close().catch(() => {});
      throw new InvalidInputError('Dataset is closed');
    }
    const r = new PullResult<unknown>(handle, options, () => this.results.delete(r), info);
    this.results.add(r);
    return r as unknown as BindingsResult | QuadsResult;
  }
  async update(text: string, options: UpdateOptions = {}) {
    options = ownOptions(options, updateKeys);
    supportedOptions('Update', options, updateKeys);
    return updateResult(
      await this.run<string>(
        published(options),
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
      published({}),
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
    const keys = ['signal', 'timeout', 'noWait', 'message', 'ifHead', 'dryRun'];
    options = capture(options, keys);
    supportedOptions('Transaction', options, keys);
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
    // a dataset that started to close since the answer has already ended its transactions
    if (this.closing) {
      await tx.rollback();
      throw new InvalidInputError('Dataset is closed');
    }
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
    options = checkLoadOptions(options);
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
            published(options),
            (cancel) => this.handle.loadBuffer(whole, json, cancel, progress.callback),
            true,
          ),
        );
        return loaded(result);
      } finally {
        progress.stop();
      }
    }
    try {
      return await this.run(
        published(options),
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
            return loaded(result);
          } catch (e) {
            upload.abort();
            // the worker may have committed before it heard of the stop
            const committed = await upload.finish().catch(() => undefined);
            if (committed !== undefined) return loaded(JSON.parse(committed));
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
    options = checkLoadOptions(options);
    if (options.transfer) throw new UnsupportedError('File loads cannot transfer a buffer');
    const json = JSON.stringify({
      ...JSON.parse(wireOptions(options)),
      toGraph: options.toGraph?.value,
    });
    const progress = makeProgress(options.onProgress);
    try {
      const result = JSON.parse(
        await this.run<string>(
          published(options),
          (cancel) => this.handle.loadPaths(paths, json, cancel, progress.callback),
          true,
        ),
      );
      return loaded(result);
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
    // The caller may change its object while the stream is read.
    const { signal, timeout } = options;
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
      signal?.removeEventListener('abort', abort);
      active.results.delete(owner);
    };
    const abort = () => {
      interrupt(signal?.reason);
      void close();
    };
    signal?.addEventListener('abort', abort, { once: true });
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            interrupt(new QueryTimeoutError());
            void close();
          }, timeout);
    const owner = { close };
    this.results.add(owner);
    const open = async () => {
      try {
        signal?.throwIfAborted();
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
                signal?.aborted || error instanceof CancelledError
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
    const maxBytes = byteLimit(resolved.maxBytes);
    const chunkBytes = chunkLimit(resolved.chunkBytes);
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
