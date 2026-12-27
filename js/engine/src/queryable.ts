import { Readable } from 'node:stream';
import type * as RDF from '@rdfjs/types';
import {
  resolveQueryOptions,
  InvalidInputError,
  UnsupportedError,
  type QueryDefaults,
  type QueryOptions,
  type UpdateOptions,
  type UpdateResult,
  type SparqlDataset,
  type QueryResult,
  type BindingsResult,
  type QuadsResult,
} from '@sparkles-rdf/common';
import type { NativeResult } from './native.js';
import { defaults } from './options.js';
import { PullResult, resultInfo } from './results.js';

export abstract class Queryable implements SparqlDataset {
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
