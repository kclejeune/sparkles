import type * as RDF from '@rdfjs/types';
import { createReadStream } from 'node:fs';
import type { Readable } from 'node:stream';
import {
  CancelledError,
  InvalidInputError,
  QueryTimeoutError,
  decodeTerm,
  encodeTerm,
  nativeError,
} from '@sparkles-rdf/common';
import { capture } from './options.js';
import { native, type NativeRdfParser, type NativeRdfSerializer } from './native.js';

export type RdfInput =
  | string
  | Uint8Array
  | Readable
  | ReadableStream<Uint8Array>
  | AsyncIterable<string | Uint8Array>
  | { path: string };
export type SerializeOptions = {
  format?: string;
  compression?: string;
  signal?: AbortSignal;
  /** Milliseconds, covering the whole stream including stalled input/output. */
  timeout?: number;
};
export type ParseOptions = SerializeOptions & {
  baseIri?: string;
  lenient?: boolean;
  factory?: RDF.DataFactory;
};

const streamKeys = ['signal', 'timeout', 'format', 'compression', 'baseIri', 'lenient', 'factory'];
const encoder = new TextEncoder();
const CHUNK = 64 << 10;
type Stopped = { stopped: true };
const STOPPED: Stopped = { stopped: true };

/** Every wait, including arbitrary user iterators, races the stream lifetime. */
class Lifetime {
  readonly token = new native.Cancellation();
  private waiters = new Set<(v: Stopped) => void>();
  private timer?: ReturnType<typeof setTimeout>;
  private abort?: () => void;
  ended = false;
  reason?: unknown;
  cleanup: () => void = () => {};
  constructor(private options: SerializeOptions) {
    if (
      options.timeout !== undefined &&
      (!Number.isSafeInteger(options.timeout) ||
        options.timeout <= 0 ||
        options.timeout > 2_147_483_647)
    )
      throw new InvalidInputError(
        'Timeout must be an integer from 1 to 2,147,483,647 milliseconds',
      );
    this.abort = () => this.stop(options.signal?.reason ?? new CancelledError());
    options.signal?.addEventListener('abort', this.abort, { once: true });
    if (options.signal?.aborted) this.abort();
    if (!this.ended && options.timeout !== undefined)
      this.timer = setTimeout(() => this.stop(new QueryTimeoutError()), options.timeout);
  }
  stop(reason?: unknown) {
    if (this.ended) return;
    this.ended = true;
    this.reason = reason;
    this.token.cancel();
    if (this.timer) clearTimeout(this.timer);
    if (this.abort) this.options.signal?.removeEventListener('abort', this.abort);
    this.cleanup();
    for (const resolve of this.waiters) resolve(STOPPED);
    this.waiters.clear();
  }
  async wait<T>(request: PromiseLike<T>): Promise<T | Stopped> {
    // Only the in-flight producer and consumer need to hear a stop. Racing
    // every chunk against one pending promise would retain all prior reactions.
    const result = await new Promise<T | Stopped>((resolve, reject) => {
      this.waiters.add(resolve);
      request.then(
        (value) => {
          this.waiters.delete(resolve);
          resolve(value);
        },
        (error) => {
          this.waiters.delete(resolve);
          reject(error);
        },
      );
      if (this.ended) resolve(STOPPED);
    });
    if (this.ended) {
      if (this.reason !== undefined) throw this.reason;
      return STOPPED;
    }
    return result;
  }
}
function isStopped(value: unknown): value is Stopped {
  return value === STOPPED;
}
function quietReturn(iterator: AsyncIterator<unknown> | Iterator<unknown>) {
  // A user producer may itself be stalled forever. Invoke cleanup, but stream
  // cancellation must not wait for that producer to acknowledge it.
  try {
    void Promise.resolve(iterator.return?.()).catch(() => {});
  } catch {
    /* cleanup best effort */
  }
}
/** Split large strings before encoding them. A boundary never separates a
 * surrogate pair. A byte view must stay attached until its last slice. */
export function* inputBytes(value: string | Uint8Array): Generator<Uint8Array> {
  if (typeof value === 'string') {
    for (let i = 0; i < value.length;) {
      let end = Math.min(value.length, i + (CHUNK >> 2));
      if (end < value.length && (value.charCodeAt(end - 1) & 0xfc00) === 0xd800) end--;
      yield encoder.encode(value.slice(i, end));
      i = end;
    }
  } else {
    if (!(value instanceof Uint8Array))
      throw new InvalidInputError('RDF input chunks must be strings or Uint8Array');
    if ('detached' in value.buffer && value.buffer.detached)
      throw new InvalidInputError('RDF input is detached');
    const length = value.byteLength;
    for (let i = 0; i < length; i += CHUNK) {
      if (value.byteLength !== length) throw new InvalidInputError('RDF input buffer changed size');
      yield value.subarray(i, i + CHUNK);
    }
  }
}

export function inputIterator(
  input: RdfInput,
): AsyncIterator<string | Uint8Array> | Iterator<string | Uint8Array> {
  if (typeof input === 'string' || input instanceof Uint8Array) return [input][Symbol.iterator]();
  if (input && typeof input === 'object' && 'path' in input)
    return createReadStream(input.path)[Symbol.asyncIterator]();
  if (input instanceof ReadableStream) {
    const reader = input.getReader();
    let released = false;
    const release = () => {
      if (!released) {
        released = true;
        reader.releaseLock();
      }
    };
    return {
      async next() {
        try {
          const r = await reader.read();
          if (r.done) release();
          return r as IteratorResult<Uint8Array>;
        } catch (e) {
          release();
          throw e;
        }
      },
      return() {
        const pending = reader.cancel();
        // cancel closes the reader synchronously even if the underlying source's
        // cancellation callback returns a never-settling promise.
        release();
        void pending.catch(() => {});
        return Promise.resolve({ done: true, value: undefined });
      },
    };
  }
  if (input && typeof input[Symbol.asyncIterator] === 'function')
    return input[Symbol.asyncIterator]();
  throw new InvalidInputError('Expected RDF text, bytes, a stream, an async iterable, or {path}');
}
const wire = (options: SerializeOptions) =>
  JSON.stringify({ ...options, signal: undefined, factory: undefined });

/** Parse RDF through bounded native channels; no dataset is materialized. */
export function parse(
  input: RdfInput,
  options: ParseOptions = {},
): AsyncIterableIterator<RDF.Quad> {
  // The input is read from the first `next()`, when the caller may have changed its object.
  options = capture(options, streamKeys);
  let life: Lifetime | undefined;
  let handle: NativeRdfParser | undefined;
  let ended = false;
  let rows: string[] = [];
  let row = 0;
  let serial: Promise<unknown> = Promise.resolve();
  const start = () => {
    if (life) return;
    life = new Lifetime(options);
    try {
      if (life.ended) throw life.reason;
      const parser = new native.NativeRdfParser(wire(options), life.token);
      handle = parser;
      const source = inputIterator(input);
      const owner = life;
      owner.cleanup = () => {
        parser.close();
        quietReturn(source);
      };
      if (owner.ended) owner.cleanup();
      void (async () => {
        try {
          while (!owner.ended) {
            const item = await owner.wait(Promise.resolve(source.next()));
            if (isStopped(item) || item.done) break;
            let empty = true;
            for (const bytes of inputBytes(item.value)) {
              if (owner.ended) break;
              empty = false;
              try {
                await owner.wait(parser.push(Buffer.from(bytes)));
              } catch (e) {
                // Native parser errors arrive on its output channel. A closed
                // input channel must not replace a syntax error with a push error.
                if (!owner.ended && nativeError(e).message.includes('RDF worker ended')) return;
                throw e;
              }
            }
            if (empty) await owner.wait(new Promise<void>((resolve) => setImmediate(resolve)));
          }
          if (!owner.ended) parser.end();
        } catch (e) {
          owner.stop(nativeError(e));
        }
      })();
    } catch (e) {
      life.stop(nativeError(e));
      throw nativeError(e);
    }
  };
  const iterator: AsyncIterableIterator<RDF.Quad> = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      const request = serial.then(async (): Promise<IteratorResult<RDF.Quad>> => {
        if (ended) return { done: true, value: undefined };
        try {
          start();
          const owner = life!;
          if (owner.ended && owner.reason !== undefined) throw owner.reason;
          if (row === rows.length) {
            const next = await owner.wait(handle!.nextQuads());
            if (isStopped(next) || next == null) {
              ended = true;
              owner.stop();
              return { done: true, value: undefined };
            }
            rows = next;
            row = 0;
          }
          return {
            done: false,
            value: decodeTerm(JSON.parse(rows[row++]), options.factory) as RDF.Quad,
          };
        } catch (e) {
          ended = true;
          life?.stop(nativeError(e));
          throw nativeError(e);
        }
      });
      serial = request.catch(() => {});
      return request;
    },
    async return() {
      ended = true;
      rows = [];
      life?.stop();
      return { done: true, value: undefined };
    },
    async throw(e?: unknown) {
      ended = true;
      rows = [];
      life?.stop(e);
      throw e;
    },
  };
  return iterator;
}

/** Serialize quads incrementally, retaining at most bounded native channel data. */
export function serialize(
  quads: Iterable<RDF.Quad> | AsyncIterable<RDF.Quad>,
  options: SerializeOptions = {},
): ReadableStream<Uint8Array> {
  options = capture(options, streamKeys);
  const life = new Lifetime(options);
  let handle: NativeRdfSerializer | undefined;
  try {
    if (life.ended) throw life.reason;
    handle = new native.NativeRdfSerializer(wire(options), life.token);
  } catch (e) {
    life.stop(nativeError(e));
    throw nativeError(e);
  }
  let source: Iterator<RDF.Quad> | AsyncIterator<RDF.Quad>;
  try {
    source =
      Symbol.asyncIterator in quads ? quads[Symbol.asyncIterator]() : quads[Symbol.iterator]();
  } catch (e) {
    life.stop(e);
    handle.close();
    throw new InvalidInputError('Expected an iterable of RDF quads');
  }
  life.cleanup = () => {
    handle.close();
    quietReturn(source);
  };
  if (life.ended) life.cleanup();
  void (async () => {
    const ended = Symbol();
    try {
      let batch: string[] = [];
      let bytes = 0;
      const flush = async () => {
        if (!batch.length || life.ended) return;
        const rows = batch;
        batch = [];
        bytes = 0;
        try {
          await life.wait(handle.push(rows));
        } catch (e) {
          // Preserve native syntax errors on the output channel. Errors from
          // the input iterator must always propagate, even with the same text.
          if (nativeError(e).message.includes('RDF worker ended')) throw ended;
          throw e;
        }
      };
      while (!life.ended) {
        const step = source.next();
        let item: IteratorResult<RDF.Quad> | Stopped;
        if ('then' in step) {
          // Never hold an interactive producer's output behind its next await.
          const request = Promise.resolve(step);
          request.catch(() => {});
          await flush();
          item = await life.wait(request);
        } else item = step;
        if (isStopped(item) || item.done || life.ended) break;
        if (item.value?.termType !== 'Quad') throw new InvalidInputError('Expected an RDF quad');
        const row = JSON.stringify(encodeTerm(item.value));
        const size = Buffer.byteLength(row);
        if (bytes + size > CHUNK) await flush();
        batch.push(row);
        bytes += size;
        if (batch.length === 256 || bytes >= CHUNK) await flush();
      }
      await flush();
      if (!life.ended) handle.end();
    } catch (e) {
      if (e === ended) return;
      life.stop(nativeError(e));
    }
  })();
  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        const bytes = await life.wait(handle.nextBytes());
        if (isStopped(bytes) || bytes === null || bytes === undefined) {
          life.stop();
          controller.close();
        } else controller.enqueue(bytes as Uint8Array);
      } catch (e) {
        life.stop(nativeError(e));
        controller.error(nativeError(e));
      }
    },
    cancel() {
      life.stop();
    },
  });
}
