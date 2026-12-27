import { setImmediate as yieldTurn } from 'node:timers/promises';
import type * as RDF from '@rdfjs/types';
import { InvalidInputError } from '@sparkles-rdf/common';

// The binary form of quads that JavaScript sends to the addon, which reads it in
// crates/sparkles-node/src/input.rs. It has the layout of a result batch: one string of
// term text and one Uint32Array with four header words (flags, term entries including
// the unused entry 0, rows and cells per row), four words per term entry, then the cells.
// An entry's first word is its kind plus a handle number shifted left by 8. A handle asks
// the addon to keep the term under that number, and later requests send the number with
// bit 31 set instead of the term. Offsets count UTF-16 units. The array may be longer
// than the request, whose length the header gives.

const NAMED = 1;
const BLANK = 2;
const TYPED = 3;
const LANG = 4;
const LANG_LTR = 5;
const LANG_RTL = 6;
const DEFAULT_GRAPH = 7;
const TRIPLE = 8;
const RESET = 1;
const XSD_STRING = 'http://www.w3.org/2001/XMLSchema#string';
const HANDLE_BIT = 0x8000_0000;
/** Handles at most, the addon's limit too. Each costs about 100 bytes on either side. */
const MAX_HANDLES = 1 << 16;

/**
 * A dataset's numbering of the IRIs and literals it has sent to the addon. A repeated
 * predicate, class or subject then crosses as a number, and the addon keeps its engine id,
 * which saves the lookup in the store's vocabulary. Blank nodes are never numbered, since
 * a transaction scopes their labels.
 */
export class TermCache {
  private iris = new Map<string, number>();
  /** typed literals by datatype and then by lexical form, so that a probe builds no key */
  private typed = new Map<string, Map<string, number>>();
  /** the lexical forms of the datatype used last, usually `xsd:string` */
  private typedLast: Map<string, number> | undefined;
  private typedLastIri = '';
  /** language-tagged literals by lexical form, tag and direction */
  private tagged = new Map<string, number>();
  private defaultGraph = 0;
  private next = 1;
  // Count UTF-16 units as well as handles so a stream of wide literals cannot
  // turn the dictionary into a second unbounded copy of the input.
  private retainedUnits = 0;
  private reset = false;
  /** the request handed to the addon: the header and the entries, then the cells */
  private head = new Uint32Array(256);
  private entries = 0;
  /** the cells of the request being encoded */
  private cells = new Uint32Array(64);
  private cellCount = 0;
  private text = '';
  private units = 0;

  /** If all four cells are already numbered, return the scratch cells with
   * null text. The synchronous native entry point pins them before yielding. */
  encodeQuad(q: RDF.Quad): { text: string | null; data: Uint32Array } {
    try {
      this.begin(1);
      if (!q || q.termType !== 'Quad') throw new InvalidInputError('Expected an RDF quad');
      this.row(
        this.cell(q.subject),
        this.cell(q.predicate),
        this.cell(q.object),
        this.cell(q.graph),
      );
      if (!this.reset && this.entries === 1) return { text: null, data: this.cells };
      return this.end(1);
    } catch (e) {
      this.forget();
      throw e;
    }
  }

  /**
   * Encode quads. The request is valid until the next one is encoded, and it is a prefix
   * of `data`, whose header gives its length.
   */
  encode(quads: readonly RDF.Quad[]): { text: string; data: Uint32Array } {
    try {
      this.begin(quads.length);
      for (const q of quads) {
        if (!q || q.termType !== 'Quad') throw new InvalidInputError('Expected an RDF quad');
        this.row(
          this.cell(q.subject),
          this.cell(q.predicate),
          this.cell(q.object),
          this.cell(q.graph),
        );
      }
      return this.end(quads.length);
    } catch (e) {
      // numbers given out for terms the addon never received must not be used
      this.forget();
      throw e;
    }
  }

  /** Encode a quad pattern, whose missing terms match any. */
  pattern(
    s?: RDF.Term | null,
    p?: RDF.Term | null,
    o?: RDF.Term | null,
    g?: RDF.Term | null,
  ): { text: string; data: Uint32Array } {
    try {
      this.begin(1);
      this.row(
        s == null ? 0 : this.cell(s),
        p == null ? 0 : this.cell(p),
        o == null ? 0 : this.cell(o),
        g == null ? 0 : this.cell(g),
      );
      return this.end(1);
    } catch (e) {
      this.forget();
      throw e;
    }
  }

  private begin(rows: number) {
    if (this.next >= MAX_HANDLES) this.forget();
    this.entries = 1;
    this.cellCount = 0;
    this.text = '';
    this.units = 0;
    if (this.cells.length < 4 * rows) this.cells = new Uint32Array(4 * rows);
  }

  private row(s: number, p: number, o: number, g: number) {
    const c = this.cells;
    const n = this.cellCount;
    c[n] = s;
    c[n + 1] = p;
    c[n + 2] = o;
    c[n + 3] = g;
    this.cellCount = n + 4;
  }

  private end(rows: number) {
    const at = 4 + 4 * this.entries;
    const n = this.cellCount;
    // The addon reads a request before the call returns, so one buffer serves them all
    // and no request allocates memory outside the JavaScript heap. The entries are
    // already in it, and the addon reads the request from its start, so the buffer is
    // handed over whole and no call makes a view of it.
    if (this.head.length < at + n) {
      const grown = new Uint32Array(Math.max(2 * this.head.length, at + n));
      grown.set(this.head.subarray(0, at));
      this.head = grown;
    }
    const data = this.head;
    const c = this.cells;
    if (n <= 64) for (let i = 0; i < n; i++) data[at + i] = c[i];
    else data.set(c.subarray(0, n), at);
    data[0] = this.reset ? RESET : 0;
    data[1] = this.entries;
    data[2] = rows;
    data[3] = 4;
    data[4] = data[5] = data[6] = data[7] = 0;
    this.reset = false;
    const text = this.text;
    this.text = '';
    return { text, data };
  }

  /** Start over, after the addon rejected a request and dropped its own table. */
  forget() {
    this.iris.clear();
    this.typed.clear();
    this.typedLast = undefined;
    this.typedLastIri = '';
    this.tagged.clear();
    this.defaultGraph = 0;
    this.next = 1;
    this.retainedUnits = 0;
    this.text = '';
    this.reset = true;
  }

  private entry(kind: number, handle: number, a: number, b: number, c: number) {
    const m = 4 + 4 * this.entries;
    if (m + 4 > this.head.length) {
      const grown = new Uint32Array(this.head.length * 2);
      grown.set(this.head);
      this.head = grown;
    }
    const d = this.head;
    d[m] = kind | (handle << 8);
    d[m + 1] = a;
    d[m + 2] = b;
    d[m + 3] = c;
    return this.entries++;
  }

  private add(value: string) {
    const start = this.units;
    this.text += value;
    this.units += value.length;
    return start;
  }

  private handle(units = 0) {
    if (this.next >= MAX_HANDLES || this.retainedUnits + units > 4 << 20) return 0;
    this.retainedUnits += units;
    return this.next++;
  }

  private iri(value: string): number {
    const known = this.iris.get(value);
    if (known !== undefined) return (known | HANDLE_BIT) >>> 0;
    const h = this.handle(value.length);
    const a = this.add(value);
    const e = this.entry(NAMED, h, a, this.units, 0);
    if (h) this.iris.set(value, h);
    return e;
  }

  /** A literal without a language, with its datatype by IRI alone, as `encodeTerm` reads it. */
  private typedLiteral(value: string, datatype: string): number {
    if (typeof datatype !== 'string') throw new TypeError('Expected an RDF/JS term');
    let values = this.typedLastIri === datatype ? this.typedLast : this.typed.get(datatype);
    const known = values?.get(value);
    if (known !== undefined) {
      this.typedLast = values;
      this.typedLastIri = datatype;
      return (known | HANDLE_BIT) >>> 0;
    }
    const c = this.iri(datatype);
    const a = this.add(value);
    const b = this.units;
    // The addon's literal owns a copy of its datatype, so each one counts it. A
    // datatype's own map is made only with a literal to keep.
    const h = this.handle(value.length + datatype.length);
    const e = this.entry(TYPED, h, a, b, c);
    if (h) {
      if (!values) this.typed.set(datatype, (values = new Map()));
      values.set(value, h);
      this.typedLast = values;
      this.typedLastIri = datatype;
    }
    return e;
  }

  private cell(term: RDF.Term | null | undefined): number {
    if (!term || typeof term.value !== 'string') throw new TypeError('Expected an RDF/JS term');
    switch (term.termType) {
      case 'NamedNode':
        return this.iri(term.value);
      case 'Literal': {
        const language = term.language;
        const direction = (term as { direction?: string }).direction ?? '';
        if (!language) {
          if (direction) throw new InvalidInputError('direction requires a language');
          return this.typedLiteral(term.value, term.datatype?.value ?? XSD_STRING);
        }
        const key = term.value + '\u0000@' + language + '\u0000' + direction;
        const known = this.tagged.get(key);
        if (known !== undefined) return (known | HANDLE_BIT) >>> 0;
        let kind: number;
        if (direction === '') kind = LANG;
        else if (direction === 'ltr') kind = LANG_LTR;
        else if (direction === 'rtl') kind = LANG_RTL;
        else throw new InvalidInputError('invalid literal direction');
        const a = this.add(term.value);
        const b = this.units;
        this.add(language);
        const h = this.handle(key.length);
        const e = this.entry(kind, h, a, b, this.units);
        if (h) this.tagged.set(key, h);
        return e;
      }
      case 'BlankNode': {
        const a = this.add(term.value);
        return this.entry(BLANK, 0, a, this.units, 0);
      }
      case 'DefaultGraph': {
        if (this.defaultGraph) return (this.defaultGraph | HANDLE_BIT) >>> 0;
        const h = this.handle();
        const e = this.entry(DEFAULT_GRAPH, h, 0, 0, 0);
        this.defaultGraph = h;
        return e;
      }
      case 'Quad': {
        const q = term as RDF.Quad;
        if (q.graph.termType !== 'DefaultGraph')
          throw new InvalidInputError('a triple term must have the default graph');
        const s = this.cell(q.subject);
        const p = this.cell(q.predicate);
        const o = this.cell(q.object);
        return this.entry(TRIPLE, 0, s, p, o);
      }
      default:
        throw new InvalidInputError(`a ${term.termType} cannot be stored`);
    }
  }
}

/** quads per request of `addAll` */
const ADD_BATCH = 4096;

// Upper bound without relying on a cache hit. An entry costs four words, a
// typed literal also references its datatype and a quoted triple owns children.
function termBytes(t: RDF.Term): number {
  if (!t || typeof t.value !== 'string') throw new InvalidInputError('Expected an RDF/JS term');
  const bytes = 16 + Buffer.byteLength(t.value);
  if (t.termType === 'Quad')
    return bytes + termBytes(t.subject) + termBytes(t.predicate) + termBytes(t.object);
  if (t.termType === 'Literal')
    return (
      bytes +
      (t.language
        ? Buffer.byteLength(t.language)
        : 16 + Buffer.byteLength(t.datatype?.value ?? XSD_STRING))
    );
  return bytes;
}

export type QuadInput = Iterable<RDF.Quad> | AsyncIterable<RDF.Quad>;

/**
 * The quads of an RDF/JS stream, and `close` to stop listening to it. A Node.js Readable and
 * most stream libraries are async iterables already. The RDF/JS interface promises only
 * `read()` and the `readable`, `end` and `error` events, so any other stream is read through
 * those. It is listened to from this call on, since it may end before the first quad is asked
 * for. The listeners go with the end, a failure, `return()` or `close()`, whichever is first,
 * and the last two also end a read that waits for the stream.
 */
export function streamQuads(stream: RDF.Stream): { quads: QuadInput; close(): void } {
  const input = stream as RDF.Stream & Partial<AsyncIterable<RDF.Quad> & Iterable<RDF.Quad>>;
  if (
    !input ||
    input[Symbol.asyncIterator] ||
    input[Symbol.iterator] ||
    typeof input.read !== 'function' ||
    typeof input.on !== 'function'
  )
    return { quads: input as unknown as QuadInput, close: () => {} };
  let ended = false;
  let closed = false;
  let failure: { error: unknown } | undefined;
  let signalled = false;
  const waiting: (() => void)[] = [];
  const signal = () => {
    signalled = true;
    for (const wake of waiting.splice(0)) wake();
  };
  const end = () => {
    ended = true;
    signal();
  };
  const fail = (error: unknown) => {
    failure ??= { error };
    signal();
  };
  const close = () => {
    if (closed) return;
    closed = true;
    input.removeListener('readable', signal);
    input.removeListener('end', end);
    input.removeListener('error', fail);
    signal();
  };
  input.on('readable', signal);
  input.on('end', end);
  input.on('error', fail);
  // An async generator would not do: its `return()` skips the cleanup before the first
  // `next()`, and waits for a pending one.
  const quads: AsyncIterableIterator<RDF.Quad, undefined> = {
    [Symbol.asyncIterator]: () => quads,
    async next() {
      try {
        while (!closed) {
          if (failure) throw failure.error;
          signalled = false;
          const value = input.read();
          if (value) return { done: false, value };
          // an event during `read()` itself is not waited for again
          if (signalled) continue;
          if (ended) break;
          await new Promise<void>((resolve) => waiting.push(resolve));
        }
      } catch (error) {
        close();
        throw error;
      }
      close();
      return { done: true, value: undefined };
    },
    async return() {
      close();
      return { done: true, value: undefined };
    },
  };
  return { quads, close };
}

export async function* quadBatches(
  input: QuadInput,
  limits: { batchSize: number; batchBytes: number },
  signal: AbortSignal,
) {
  const source =
    (input as AsyncIterable<RDF.Quad>)?.[Symbol.asyncIterator]?.() ??
    (input as Iterable<RDF.Quad>)?.[Symbol.iterator]?.();
  if (!source) throw new InvalidInputError('Expected an iterable of RDF quads');
  let batch: RDF.Quad[] = [];
  let bytes = 32; // header and sentinel
  let ended = false;
  let interrupt: ((reason: unknown) => void) | undefined;
  const abort = () => interrupt?.(signal.reason);
  signal.addEventListener('abort', abort);
  try {
    while (true) {
      signal.throwIfAborted();
      const next = source.next();
      const row =
        'then' in next
          ? await new Promise<IteratorResult<RDF.Quad>>((resolve, reject) => {
              interrupt = reject;
              next.then(resolve, reject);
              if (signal.aborted) abort();
            })
          : next;
      interrupt = undefined;
      signal.throwIfAborted();
      if (row.done) {
        ended = true;
        break;
      }
      const q = row.value;
      if (q?.termType !== 'Quad') throw new InvalidInputError('Expected an RDF quad');
      const size =
        16 +
        termBytes(q.subject) +
        termBytes(q.predicate) +
        termBytes(q.object) +
        termBytes(q.graph);
      if (batch.length && bytes + size > limits.batchBytes) {
        yield batch;
        await yieldTurn();
        batch = [];
        bytes = 32;
      }
      batch.push(q);
      bytes += size;
      if (batch.length >= Math.min(ADD_BATCH, limits.batchSize) || bytes >= limits.batchBytes) {
        yield batch;
        await yieldTurn();
        batch = [];
        bytes = 32;
      }
    }
    if (batch.length) yield batch;
  } finally {
    signal.removeEventListener('abort', abort);
    if (!ended) {
      try {
        void Promise.resolve(source.return?.()).catch(() => {});
      } catch {
        /* preserve the original failure */
      }
    }
  }
}
