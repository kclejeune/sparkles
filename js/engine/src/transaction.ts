import type * as RDF from '@rdfjs/types';
import {
  ownOptions,
  resolveQueryOptions,
  supportedOptions,
  nativeError,
  InvalidInputError,
  UnsupportedError,
  CancelledError,
  ConflictError,
  QueryTimeoutError,
  receiptOf,
  type OperationOptions,
  type QueryOptions,
  type UpdateOptions,
  type UpdateResult,
  type CommitReceipt,
  type QueryDefaults,
  type QueryResult,
  type BindingsResult,
  type QuadsResult,
} from '@sparkles-rdf/common';
import { adminResult, type Configuration } from './admin.js';
import {
  native,
  type NativeResult,
  type NativeTransaction,
  type NativeCancellation,
  type NativeDataset,
} from './native.js';
import type { Dataset } from './dataset.js';
import { quadBatches, type QuadInput } from './terms.js';
import {
  transactionContext,
  termsOf,
  defaults,
  INLINE_ROWS,
  scanInfo,
  settledTrue,
  settledFalse,
  checkLoadOptions,
  makeProgress,
  describeCallback,
  wireOptions,
  queryWireOptions,
  updateResult,
  pattern,
  type LoadOptions,
} from './options.js';
import { inputBytes, inputIterator, type RdfInput } from './rdf.js';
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
    // last, since ending the transaction clears the timers
    if (options.signal?.aborted) this.abortListener();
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
  /**
   * Queue a request. It runs after the ones before it, when the caller may have changed its
   * options, so `encode` turns them into their wire form at once.
   */
  private async call<T>(
    options: OperationOptions,
    f: (cancel: NativeCancellation, wire: string) => T | Promise<T>,
    encode: (cancel: NativeCancellation) => string = () => '',
  ): Promise<T> {
    this.checkProducer();
    const { signal, timeout } = options;
    if (this.ended) throw new InvalidInputError('Transaction has ended');
    signal?.throwIfAborted();
    // only an operation that takes the token gets one; a write such as `add` does not
    const token = f.length >= 1 ? new native.Cancellation() : undefined;
    const wire = encode(token!);
    if (token) this.tokens.add(token);
    const abort = () => token?.cancel();
    signal?.addEventListener('abort', abort, { once: true });
    let timedOut = false;
    const timer =
      timeout === undefined
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            abort();
          }, timeout);
    const request = this.requests.then(async () => {
      if (this.ended) throw new InvalidInputError('Transaction has ended');
      return f(token!, wire);
    });
    this.requests = request.catch(() => {});
    this.inflight++;
    try {
      const value = await request;
      if (signal?.aborted || timedOut) {
        // nobody receives the result of a request that was stopped as it answered
        const handle = value as { close?(): Promise<void> } | null;
        if (typeof handle?.close === 'function') await handle.close().catch(() => {});
        throw timedOut && !signal?.aborted ? new QueryTimeoutError() : signal!.reason;
      }
      return value;
    } catch (e) {
      if (signal?.aborted) throw signal.reason;
      if (timedOut) throw new QueryTimeoutError();
      throw nativeError(e);
    } finally {
      this.inflight--;
      if (timer) clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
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
    // a transaction that ended since the answer has already closed its results
    if (this.ended) {
      void handle.close().catch(() => {});
      throw new InvalidInputError('Transaction has ended');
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
    return this.call(
      options,
      (cancel, wire) => this.handle.query(text, wire, cancel),
      (cancel) => queryWireOptions(options, cancel),
    );
  }
  async update(text: string, options: UpdateOptions = {}) {
    const keys = [
      'signal',
      'timeout',
      'baseIri',
      'prefixes',
      'aggregateErrors',
      'dryRun',
      'ifHead',
    ];
    options = ownOptions(options, keys);
    supportedOptions('Transaction update', options, keys);
    if (options.dryRun)
      throw new UnsupportedError('Transaction dryRun is unsupported; use dataset update dryRun');
    if (options.ifHead !== undefined)
      throw new UnsupportedError(
        'Transaction update ifHead is unsupported; set it when beginning the transaction',
      );
    return updateResult(
      await this.call<string>(
        options,
        (cancel, wire) => this.handle.update(text, wire, cancel),
        () => wireOptions(options),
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
    const keys = ['signal', 'timeout', 'includeInferred', 'inference', 'maxMemoryBytes'];
    options = ownOptions(options, keys);
    supportedOptions('Transaction algorithmStats', options, keys);
    const wanted = JSON.stringify(request);
    const text = await this.call(
      options,
      (cancel, wire) => this.handle.algorithmStats(wanted, wire, cancel),
      () => wireOptions(options),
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
