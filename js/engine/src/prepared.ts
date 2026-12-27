import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  factory,
  decodeTerm,
  ownOptions,
  queryKeys,
  resolveQueryOptions,
  supportedOptions,
  nativeError,
  InvalidInputError,
  UnsupportedError,
  type OperationOptions,
  type QueryOptions,
  type QueryResult,
  type BindingsResult,
  type QuadsResult,
  type QueryDefaults,
} from '@sparkles-rdf/common';
import type { Dataset } from './dataset.js';
import { native, type NativeDataset, type NativePreparedQuery } from './native.js';
import {
  defaults,
  makeProgress,
  describeCallback,
  queryWireOptions,
  termsOf,
  transactionContext,
} from './options.js';
import { PullResult, resultInfo } from './results.js';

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
    return bindings !== undefined ? { ...ownOptions(options, queryKeys), bindings } : options;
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
    const r = await this.query(bindings, {
      ...ownOptions(options, queryKeys),
      execution: 'streaming',
    });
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
