import { Readable } from 'node:stream';
import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  LazyBindings,
  factory,
  decodeTerm,
  addWireTerms,
  wireCells,
  nativeError,
  InvalidInputError,
  CancelledError,
  type QueryOptions,
  type QuadsResult,
} from '@sparkles-rdf/common';
import type { NativeBatch, NativeResult } from './native.js';
import type { TermCache } from './terms.js';
import { defaults, scanInfo } from './options.js';

export function resultInfo(handle: NativeResult) {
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

export class PullResult<T> implements AsyncIterable<T>, AsyncIterator<T> {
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
    // once the caller has registered the result, since closing it takes it off again
    if (options.signal?.aborted) queueMicrotask(this.abort);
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

/** What stops an upload before its input ends: the caller's abort or the worker's end. */
export const ABORTED = Symbol('aborted');
export const WORKER_ENDED = Symbol('worker ended');
export type Interrupt = typeof ABORTED | typeof WORKER_ENDED;

/** A native chunk as bytes that a consumer may transfer, without a copy where it owns them. */
export function ownBytes(chunk: Uint8Array): Uint8Array<ArrayBuffer> {
  const { buffer, byteOffset, byteLength } = chunk;
  // a small Buffer can be a part of memory that Node.js shares between many
  if (!(buffer instanceof ArrayBuffer) || buffer.byteLength !== byteLength)
    return new Uint8Array(chunk);
  return new Uint8Array(buffer, byteOffset, byteLength);
}

/** the longest batch text, in UTF-16 units, that a term may keep alive */
export const PINNED_UNITS = 256;
// Sliced V8 strings can retain the entire dictionary. Decode independent ranges
// from a backing copy once per entry, including nested triple terms. Text that is all
// ASCII, as most is, gives strings of one byte per character. The text of a point lookup
// is shorter than the copy is worth, so its terms are slices that may retain it.
export function detachedCells(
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
export const readCell = (get: () => RDF.Term) => get();
export const ownCell = (term: RDF.Term) => term;
export function unknownTerm(): never {
  throw new InvalidInputError('Unknown continued term');
}

/**
 * Cuts ranges out of a batch's text for terms that outlive it. A call into the runtime
 * per term would cost more than the term, so a range is a slice of a copied piece of at
 * most `PINNED_UNITS`, which is all the text that a kept term keeps alive besides its
 * own. A longer range is copied alone.
 */
export function detachedText(text: string): (a: number, b: number) => string {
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

export function decodeQuads({ text, data }: NativeBatch, f?: RDF.DataFactory): RDF.Quad[] {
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
export function readyQuads(quads: RDF.Quad[], closed: () => boolean) {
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
export function deferredQuads(source: QuadsResult | Promise<QuadsResult>) {
  // a failed match reports to whoever reads it, and one that nobody reads stays quiet
  if (source instanceof Promise) source.catch(() => {});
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
